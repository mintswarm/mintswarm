//! [`Ingest`], which brings one verified GitHub delivery into the watch log: it normalises the
//! delivery, resolves its repository to the project that names it, appends it in one store call,
//! retrying a [`StoreFailure::Retry`] or [`StoreFailure::Unanswered`] error for a bounded time,
//! and moves the head watch forward (design 6.2, 6.3).
//!
//! An append that got no answer, [`StoreFailure::Unanswered`], may or may not have happened, and
//! one try of it can outlast the whole retry window: a pool wait and the store's answer limit for
//! each of its statements. So it gets one further try even once the window has passed, unless a
//! stop's deadline passes first. A repeated append of a delivery that was stored is a duplicate.
//!
//! A delivery whose repository no project names is dropped, never stored, and returned as
//! [`IngestError::Unrouted`] for its caller to log; one that names no repository, such as a
//! `ping` or an `installation` event, is stored as any other. The repository is resolved through
//! the routes of the [`ProjectSenders`], the one map from an event's repository to its project.
//!
//! An echo linking hook set with [`Ingest::with_echo_links`] is awaited for each `issue_comment`,
//! `pull_request_review`, `issues` or `pull_request` delivery of a routed project after it is
//! routed and before its first append try, with an [`EchoDelivery`]: the project, the delivery
//! id, the event, the parsed payload and the receipt time. A [`EchoLink::Matched`] sets the
//! event's action reference to the record's id, and [`EchoLink::Unmatched`] sets the attribute
//! `echo` to `unmatched`, so the stored event already carries them and no reader sees it
//! without. A hook that still fails is logged once with the delivery, and the event is appended
//! with neither. A redelivery runs the hook again, which finds the record the delivery claimed.
//!
//! A hand-off set with [`Ingest::with_hand_off`] is given each delivery of a routed project once
//! it is stored or found a duplicate, with the normalised event and its raw payload.
//!
//! A settings-push hook set with [`Ingest::with_settings_pushes`] is given each `push` delivery of
//! a routed project the same way, after every other hook, with the normalised event; `serve`
//! marks the project's trust loop for a re-read when the push moved its settings location.
//!
//! An installation hook set with [`Ingest::with_installation_changes`] is awaited for each
//! stored or duplicate delivery that [`installation_change`] reads as an installation's
//! permission or repository change (R14), routed or not, with the installation's id.
//!
//! A revocation hook set with [`Ingest::with_authorisation_revoked`] is awaited for each stored
//! or duplicate delivery that [`authorisation_revoked`] reads as a `github_app_authorization`
//! `revoked` delivery, with the sender's GitHub user id, only when it came in through
//! [`Ingest::ingest_from`] on the sign-in App's path, the envoy's. [`Ingest::ingest`] takes a
//! delivery of no known App, for which no App-specific hook runs.
//!
//! A membership hook set with [`Ingest::with_membership_changes`] is awaited the same way, on the
//! sign-in App's path only, for each stored or duplicate `member`, `membership`, `organization`
//! or `team` delivery that [`membership_change`] reads, with that change.
//!
//! On every path, a stored or duplicate `issues` or `pull_request` delivery that
//! [`item_availability::event`] reads as a change to an item's labels, assignees or state is
//! followed by that item's `availability.item_changed`, appended through the store with no
//! delivery key, so a redelivery appends it again. The head moves to it once it is appended.
//!
//! Each hook, and the `availability.item_changed` append, is tried once whatever the append's
//! retries used, or before them for the echo linking hook, then retried every
//! [`APPEND_RETRY_INTERVAL`] within a window of its own of [`APPEND_RETRY_FOR`], racing the
//! stop's deadline. A hook or append that still fails is logged once, naming the installation,
//! the GitHub user id, the event and action, the delivery, or the item, and the delivery's
//! outcome stands.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::AppRole;
use mintswarm_proto::watch::v1;
use tokio::sync::watch;
use tokio::time::Instant;

use super::echo::EchoLink;
use super::membership::{MembershipChange, membership_change};
use super::service::advance;
use super::store::{AppendOutcome, StoreFailure, WatchLog};
use super::{
    Cursor, Normalised, ProjectSenders, StopMark, WatchError, chain, item_availability, normalise,
};
use crate::projects::Route;

/// The attribute echo linking sets on a created comment via the sign-in App that no user action
/// record matched.
pub const ECHO_ATTRIBUTE: &str = "echo";

/// The value of [`ECHO_ATTRIBUTE`] on such a comment.
pub const UNMATCHED: &str = "unmatched";

/// How long [`Ingest::ingest`] waits between two tries of an append that failed with a
/// [`StoreFailure::Retry`] or a [`StoreFailure::Unanswered`] error.
pub const APPEND_RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// How long [`Ingest::ingest`] keeps retrying an append, from its first try: the window for
/// every try except the one further try after an unanswered append.
pub const APPEND_RETRY_FOR: Duration = Duration::from_secs(30);

/// When an append that failed is tried again: within the retry window, and once past it after
/// an unanswered append.
#[derive(Debug)]
pub(super) struct Retries {
    /// The end of the retry window.
    give_up: Instant,
    /// Whether the one further try past the window has been taken.
    further_used: bool,
}

impl Retries {
    /// The retries of an append whose first try begins now.
    pub(super) fn new() -> Self {
        Self {
            give_up: Instant::now() + APPEND_RETRY_FOR,
            further_used: false,
        }
    }

    /// Whether an append that failed as `failure` is tried again after
    /// [`APPEND_RETRY_INTERVAL`]: a [`StoreFailure::Retry`] or [`StoreFailure::Unanswered`]
    /// failure while that try begins within the window, and an unanswered one once past it, if
    /// the further try is still unused, which this marks used. Nothing else is tried again.
    pub(super) fn again(&mut self, failure: StoreFailure) -> bool {
        match failure {
            StoreFailure::Retry | StoreFailure::Unanswered
                if Instant::now() + APPEND_RETRY_INTERVAL <= self.give_up =>
            {
                true
            }
            StoreFailure::Unanswered if !self.further_used => {
                self.further_used = true;
                true
            }
            StoreFailure::Retry
            | StoreFailure::Unanswered
            | StoreFailure::Recreated
            | StoreFailure::Permanent => false,
        }
    }
}

/// Why a delivery was not stored.
#[derive(Debug, thiserror::Error)]
pub enum IngestError<E: std::error::Error + 'static> {
    /// The delivery has no delivery id or event name, or its body is not a JSON object.
    #[error(transparent)]
    Payload(WatchError),
    /// No project names the delivery's repository, so it was dropped.
    #[error("no project names the repository {repository:?}; the delivery is dropped")]
    Unrouted {
        /// The delivery's repository, as its payload gives it.
        repository: String,
    },
    /// The store failed permanently, or still failed when the retries ran out.
    #[error("the watch log store failed")]
    Store(#[source] E),
    /// The store was recreated under this instance.
    #[error("the watch log store was recreated")]
    Recreated(#[source] E),
    /// The drain deadline passed before the append was done. The event may still have been
    /// stored, in which case a redelivery is a duplicate.
    #[error("the stop deadline passed before the delivery was stored")]
    Undrained,
}

/// One delivery of a routed project, as the echo linking hook is given it.
#[derive(Debug, Clone)]
pub struct EchoDelivery {
    /// The project the delivery's repository routes to.
    pub project: ProjectId,
    /// The delivery's id.
    pub delivery: String,
    /// The delivery's event.
    pub event: String,
    /// The delivery's payload.
    pub payload: Arc<serde_json::Value>,
    /// When the delivery was received.
    pub received_at: SystemTime,
}

/// What [`Ingest`] awaits for a routed delivery before its append: given the delivery, the
/// record of the write it echoes, [`EchoLink::Unmatched`] for one that must be flagged, or
/// `None`. Its error is logged, never returned.
pub type EchoLinks = Arc<
    dyn Fn(EchoDelivery) -> Pin<Box<dyn Future<Output = Result<Option<EchoLink>, String>> + Send>>
        + Send
        + Sync,
>;

/// What [`Ingest`] hands each stored delivery of a routed project to: the project and the
/// delivery. It is called on the ingest path, so it must not wait.
pub type HandOff = Arc<dyn Fn(&ProjectId, &Normalised) + Send + Sync>;

/// What [`Ingest`] awaits for an installation's permission or repository change: given the
/// installation's id, it drops whatever the plane caches of that installation's grants. Its
/// error is logged, never returned.
pub type InstallationChanges =
    Arc<dyn Fn(u64) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// What [`Ingest`] awaits for a `github_app_authorization` `revoked` delivery to the sign-in
/// App's path: given the sender's GitHub user id, it revokes that person's GitHub link. Its
/// error is logged, never returned.
pub type AuthorisationRevoked =
    Arc<dyn Fn(u64) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// What [`Ingest`] awaits for a membership or collaborator delivery to the sign-in App's path
/// that [`membership_change`] reads: given the change, it ends the sessions and drops the
/// RepoRole entries the change affects. Its error is logged, never returned.
pub type MembershipChanged = Arc<
    dyn Fn(MembershipChange) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// The sender's GitHub user id of a delivery of `event` with `payload` that reports a person's
/// grant of the App revoked: `github_app_authorization` with `revoked` and `sender.id`. `None`
/// for any other event or action, and for a payload without `sender.id`.
pub fn authorisation_revoked(event: &str, payload: &serde_json::Value) -> Option<u64> {
    if event != "github_app_authorization" {
        return None;
    }
    if payload.get("action")?.as_str()? != "revoked" {
        return None;
    }
    payload.get("sender")?.get("id")?.as_u64()
}

/// The installation id of a delivery of `event` with `payload` that changes an installation's
/// permissions or repositories (R14): `installation` with `created`, `deleted`, `suspend`,
/// `unsuspend` or `new_permissions_accepted`, and `installation_repositories` with `added` or
/// `removed`. `None` for any other event or action, and for a payload without
/// `installation.id`.
pub fn installation_change(event: &str, payload: &serde_json::Value) -> Option<u64> {
    let action = payload.get("action")?.as_str()?;
    let listed = match event {
        "installation" => matches!(
            action,
            "created" | "deleted" | "suspend" | "unsuspend" | "new_permissions_accepted"
        ),
        "installation_repositories" => matches!(action, "added" | "removed"),
        _ => false,
    };
    if !listed {
        return None;
    }
    payload.get("installation")?.get("id")?.as_u64()
}

/// Ingest over the store `S`: the store, the head watch the watch service wakes on, how
/// senders are classed, per project, the hand-off, the installation hook, the revocation hook,
/// the membership hook and the settings-push hook, if any.
pub struct Ingest<S> {
    store: Arc<S>,
    head: Arc<watch::Sender<Option<Cursor>>>,
    senders: ProjectSenders,
    hand_off: Option<HandOff>,
    installation_changes: Option<InstallationChanges>,
    authorisation_revoked: Option<AuthorisationRevoked>,
    membership_changes: Option<MembershipChanged>,
    settings_pushes: Option<HandOff>,
    echo_links: Option<EchoLinks>,
    /// The mark a stop sets with its drain deadline, which cuts the permission lookups in flight.
    stop: Option<StopMark>,
}

impl<S: std::fmt::Debug> std::fmt::Debug for Ingest<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ingest")
            .field("store", &self.store)
            .field("head", &self.head)
            .field("senders", &self.senders)
            .field("hand_off", &self.hand_off.is_some())
            .field("installation_changes", &self.installation_changes.is_some())
            .field(
                "authorisation_revoked",
                &self.authorisation_revoked.is_some(),
            )
            .field("membership_changes", &self.membership_changes.is_some())
            .field("settings_pushes", &self.settings_pushes.is_some())
            .field("echo_links", &self.echo_links.is_some())
            .field("stop", &self.stop)
            .finish()
    }
}

impl<S: WatchLog> Ingest<S> {
    /// Ingest into `store`, moving `head` and classing senders with `senders`, by each
    /// delivery's repository.
    pub fn new(
        store: Arc<S>,
        head: Arc<watch::Sender<Option<Cursor>>>,
        senders: ProjectSenders,
    ) -> Self {
        Self {
            store,
            head,
            senders,
            hand_off: None,
            installation_changes: None,
            authorisation_revoked: None,
            membership_changes: None,
            settings_pushes: None,
            echo_links: None,
            stop: None,
        }
    }

    /// The ingest whose permission lookups end at the deadline `stop` is marked with once a
    /// stop begins, even those already in flight ([`ProjectSenders::look_up`]).
    #[must_use]
    pub fn with_stop(mut self, stop: StopMark) -> Self {
        self.stop = Some(stop);
        self
    }

    /// The ingest awaiting `hook` for each `issue_comment`, `pull_request_review`, `issues` or
    /// `pull_request` delivery of a routed project before its append, and setting the action
    /// reference or the `echo` attribute it gives: never for an unrouted delivery or one that
    /// names no repository.
    #[must_use]
    pub fn with_echo_links(mut self, hook: EchoLinks) -> Self {
        self.echo_links = Some(hook);
        self
    }

    /// The ingest handing each `push` delivery of a routed project to `hook`, once it is appended
    /// or found a duplicate and every other hook has run: never for an unrouted delivery or one
    /// that was not stored.
    #[must_use]
    pub fn with_settings_pushes(mut self, hook: HandOff) -> Self {
        self.settings_pushes = Some(hook);
        self
    }

    /// The ingest awaiting `hook` with the change for each stored or duplicate delivery to the
    /// sign-in App's path that [`membership_change`] reads, routed or naming no repository.
    #[must_use]
    pub fn with_membership_changes(mut self, hook: MembershipChanged) -> Self {
        self.membership_changes = Some(hook);
        self
    }

    /// The ingest awaiting `hook` with the sender's GitHub user id for each stored or duplicate
    /// delivery to the sign-in App's path that [`authorisation_revoked`] reads as a revoked
    /// grant, routed or not.
    #[must_use]
    pub fn with_authorisation_revoked(mut self, hook: AuthorisationRevoked) -> Self {
        self.authorisation_revoked = Some(hook);
        self
    }

    /// The ingest awaiting `hook` with the installation's id for each stored or duplicate
    /// delivery that [`installation_change`] reads as an installation change, routed or not.
    #[must_use]
    pub fn with_installation_changes(mut self, hook: InstallationChanges) -> Self {
        self.installation_changes = Some(hook);
        self
    }

    /// The ingest handing each delivery of a routed project to `hand_off`, once it is appended
    /// or found a duplicate: never for an unrouted delivery, one that names no repository, or
    /// one that was not stored.
    #[must_use]
    pub fn with_hand_off(mut self, hand_off: HandOff) -> Self {
        self.hand_off = Some(hand_off);
        self
    }

    /// Stores the delivery `delivery` of `event` with the verified raw `body`, received at `at`.
    ///
    /// It reads the permissions its senders' classes wait on ([`ProjectSenders::look_up`]),
    /// within [`LOOKUP_BUDGET`](super::LOOKUP_BUDGET), each racing `deadline` and the stop's mark
    /// ([`Ingest::with_stop`]) and unknown when it loses, normalises once, then resolves the event's repository through the senders' routes: an
    /// unknown one gives [`IngestError::Unrouted`] and stores nothing, and an empty or resolved
    /// one goes on to the append. It appends, retrying a [`StoreFailure::Retry`] or
    /// [`StoreFailure::Unanswered`] error every [`APPEND_RETRY_INTERVAL`] for up to
    /// [`APPEND_RETRY_FOR`], and an unanswered append once more past that. `deadline` is the drain
    /// deadline of a stop, `None` before it: each try and each wait races it, and when it wins
    /// the result is [`IngestError::Undrained`]. A dropped append either never committed, and
    /// its connection is closed, or committed, and a redelivery is then a duplicate. On
    /// [`AppendOutcome::Appended`] the head moves to the new event, never back. On either
    /// outcome, a delivery whose repository routes to a project then goes to the hand-off.
    ///
    /// It is a delivery of no known App: the installation hook runs for it, and no
    /// App-specific hook does ([`Ingest::ingest_from`]).
    pub async fn ingest(
        &self,
        delivery: &str,
        event: &str,
        body: Vec<u8>,
        at: SystemTime,
        deadline: Option<Instant>,
    ) -> Result<AppendOutcome, IngestError<S::Error>> {
        self.ingest_as(None, delivery, event, body, at, deadline)
            .await
    }

    /// [`Ingest::ingest`] of a delivery that came in on the path of the App `app`: on the
    /// sign-in App's path, a stored or duplicate revoked grant also awaits the revocation hook,
    /// and a membership or collaborator delivery the membership hook.
    pub async fn ingest_from(
        &self,
        app: AppRole,
        delivery: &str,
        event: &str,
        body: Vec<u8>,
        at: SystemTime,
        deadline: Option<Instant>,
    ) -> Result<AppendOutcome, IngestError<S::Error>> {
        self.ingest_as(Some(app), delivery, event, body, at, deadline)
            .await
    }

    /// [`Ingest::ingest`] of a delivery of `app`, `None` for no known App.
    async fn ingest_as(
        &self,
        app: Option<AppRole>,
        delivery: &str,
        event: &str,
        body: Vec<u8>,
        at: SystemTime,
        deadline: Option<Instant>,
    ) -> Result<AppendOutcome, IngestError<S::Error>> {
        let classes = self
            .senders
            .look_up(event, &body, deadline, self.stop.as_ref())
            .await;
        let mut normalised =
            normalise(delivery, event, body, &classes).map_err(IngestError::Payload)?;
        let repository = normalised
            .event
            .subject
            .as_ref()
            .map_or("", |subject| subject.repository.as_str());
        let project = match self.senders.routes().route(Host::Github, repository) {
            Route::Unknown => {
                return Err(IngestError::Unrouted {
                    repository: repository.to_owned(),
                });
            }
            Route::NoRepository => None,
            Route::Project(project) => Some(project.clone()),
        };
        if let Some(project) = &project {
            self.echo_linked(project, delivery, event, &mut normalised, at, deadline)
                .await;
        }
        let mut retries = Retries::new();
        loop {
            let attempt = self.store.append(
                normalised.event.clone(),
                normalised.payload.clone(),
                Some(delivery.to_owned()),
                at,
            );
            let error = match until(deadline, attempt).await {
                None => return Err(IngestError::Undrained),
                Some(Ok(outcome)) => {
                    if let AppendOutcome::Appended(id) = outcome
                        && let Ok(cursor) = Cursor::new(self.store.epoch(), id)
                    {
                        advance(&self.head, Some(cursor));
                    }
                    if let (Some(hand_off), Some(project)) = (&self.hand_off, &project) {
                        hand_off(project, &normalised);
                    }
                    self.item_changed(event, &normalised, at, deadline).await;
                    self.installation_changed(event, &normalised.payload, deadline)
                        .await;
                    if app == Some(AppRole::SignIn) {
                        self.grant_revoked(event, &normalised.payload, deadline)
                            .await;
                        self.membership_changed(event, &normalised.payload, deadline)
                            .await;
                    }
                    if event == "push"
                        && let (Some(hook), Some(project)) = (&self.settings_pushes, &project)
                    {
                        hook(project, &normalised);
                    }
                    return Ok(outcome);
                }
                Some(Err(error)) => error,
            };
            match S::failure(&error) {
                StoreFailure::Recreated => return Err(IngestError::Recreated(error)),
                failure if retries.again(failure) => {}
                _ => return Err(IngestError::Store(error)),
            }
            if until(deadline, tokio::time::sleep(APPEND_RETRY_INTERVAL))
                .await
                .is_none()
            {
                return Err(IngestError::Undrained);
            }
        }
    }
}

impl<S: WatchLog> Ingest<S> {
    /// Appends the `availability.item_changed` of a stored delivery of `event` normalised as
    /// `normalised`, at `at`, when [`item_availability::event`] gives one, as [`retried`] does,
    /// moving the head once it is appended and logging an append that still fails once with
    /// the item.
    async fn item_changed(
        &self,
        event: &str,
        normalised: &Normalised,
        at: SystemTime,
        deadline: Option<Instant>,
    ) {
        let Some(changed) = item_availability::event(event, normalised) else {
            return;
        };
        let appended = retried(deadline, || async {
            let outcome = self
                .store
                .append(changed.clone(), Vec::new(), None, at)
                .await
                .map_err(|error| chain(&error))?;
            if let AppendOutcome::Appended(id) = outcome
                && let Ok(cursor) = Cursor::new(self.store.epoch(), id)
            {
                advance(&self.head, Some(cursor));
            }
            Ok(())
        })
        .await;
        if let Err(error) = appended {
            let subject = changed.subject.unwrap_or_default();
            tracing::warn!(
                repository = %subject.repository,
                number = subject.number,
                error = %error,
                "the availability.item_changed of an item could not be appended"
            );
        }
    }
}

impl<S> Ingest<S> {
    /// Awaits the echo linking hook for a routed delivery `delivery` of `event` to `project`,
    /// normalised as `normalised` and received at `at`, when one is set and the event is one an
    /// echo can be, as [`retried`] does: a match sets the event's action reference, and an
    /// unmatched echo the attribute `echo`. A hook that still fails is logged once with the
    /// delivery, and the event is left as it is.
    async fn echo_linked(
        &self,
        project: &ProjectId,
        delivery: &str,
        event: &str,
        normalised: &mut Normalised,
        at: SystemTime,
        deadline: Option<Instant>,
    ) {
        let Some(hook) = &self.echo_links else {
            return;
        };
        if !matches!(
            event,
            "issue_comment" | "pull_request_review" | "issues" | "pull_request"
        ) {
            return;
        }
        let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&normalised.payload) else {
            return;
        };
        let echo = EchoDelivery {
            project: project.clone(),
            delivery: delivery.to_owned(),
            event: event.to_owned(),
            payload: Arc::new(payload),
            received_at: at,
        };
        match retried(deadline, || hook(echo.clone())).await {
            Ok(None) => {}
            Ok(Some(EchoLink::Matched(action))) => {
                normalised.event.action = Some(v1::ActionRef {
                    action_id: action.0,
                });
            }
            Ok(Some(EchoLink::Unmatched)) => {
                normalised
                    .event
                    .attributes
                    .insert(ECHO_ATTRIBUTE.to_owned(), UNMATCHED.to_owned());
            }
            Err(error) => {
                tracing::warn!(
                    project = %project.0,
                    delivery,
                    event,
                    error = %error,
                    "the echo of a delivery could not be linked"
                );
            }
        }
    }

    /// Awaits the membership hook for a stored delivery of `event` with `payload` to the
    /// sign-in App's path, when one is set and [`membership_change`] reads the delivery, as
    /// [`retried`] does, logging a hook that still fails once with the event and action.
    async fn membership_changed(&self, event: &str, payload: &[u8], deadline: Option<Instant>) {
        let Some(hook) = &self.membership_changes else {
            return;
        };
        if !matches!(event, "member" | "membership" | "organization" | "team") {
            return;
        }
        let Ok(payload) = serde_json::from_slice::<serde_json::Value>(payload) else {
            return;
        };
        let Some(change) = membership_change(event, &payload) else {
            return;
        };
        if let Err(error) = retried(deadline, || hook(change.clone())).await {
            let action = payload
                .get("action")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            tracing::warn!(
                event,
                action,
                error = %error,
                "the sessions and roles of a membership change could not be updated"
            );
        }
    }

    /// Awaits the installation hook for a stored delivery of `event` with `payload`, when one is
    /// set and the delivery is an installation change, as [`retried`] does, logging a hook that
    /// still fails once with the installation's id.
    async fn installation_changed(&self, event: &str, payload: &[u8], deadline: Option<Instant>) {
        let Some(hook) = &self.installation_changes else {
            return;
        };
        if !matches!(event, "installation" | "installation_repositories") {
            return;
        }
        let Some(installation) = serde_json::from_slice(payload)
            .ok()
            .and_then(|payload| installation_change(event, &payload))
        else {
            return;
        };
        if let Err(error) = retried(deadline, || hook(installation)).await {
            tracing::warn!(
                installation,
                error = %error,
                "the cached grants of an installation could not be dropped"
            );
        }
    }

    /// Awaits the revocation hook for a stored delivery of `event` with `payload` to the
    /// sign-in App's path, when one is set and the delivery is a revoked grant, as [`retried`]
    /// does, logging a hook that still fails once with the GitHub user id.
    async fn grant_revoked(&self, event: &str, payload: &[u8], deadline: Option<Instant>) {
        let Some(hook) = &self.authorisation_revoked else {
            return;
        };
        if event != "github_app_authorization" {
            return;
        }
        let Some(github_user) = serde_json::from_slice(payload)
            .ok()
            .and_then(|payload| authorisation_revoked(event, &payload))
        else {
            return;
        };
        if let Err(error) = retried(deadline, || hook(github_user)).await {
            tracing::warn!(
                github_user,
                error = %error,
                "the GitHub link of a revoked grant could not be revoked"
            );
        }
    }
}

/// Runs `hook` once, unraced, then again every [`APPEND_RETRY_INTERVAL`] while a try begins
/// within [`APPEND_RETRY_FOR`] of the first, each wait and try racing `deadline`: `Ok` once a
/// try succeeds, and the last error when the window or the deadline ends the tries.
async fn retried<T, F, Fut>(deadline: Option<Instant>, hook: F) -> Result<T, String>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let give_up = Instant::now() + APPEND_RETRY_FOR;
    let mut error = match hook().await {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    while Instant::now() + APPEND_RETRY_INTERVAL <= give_up {
        if until(deadline, tokio::time::sleep(APPEND_RETRY_INTERVAL))
            .await
            .is_none()
        {
            break;
        }
        match until(deadline, hook()).await {
            None => break,
            Some(Ok(value)) => return Ok(value),
            Some(Err(again)) => error = again,
        }
    }
    Err(error)
}

/// `future`'s output, or `None` when `deadline` comes first.
async fn until<F: Future>(deadline: Option<Instant>, future: F) -> Option<F::Output> {
    match deadline {
        None => Some(future.await),
        Some(deadline) => tokio::time::timeout_at(deadline, future).await.ok(),
    }
}
