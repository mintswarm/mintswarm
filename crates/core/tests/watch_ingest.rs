//! `Ingest` and `follow_head` over `MemoryWatchLog` and a scripted store, under paused tokio
//! time: sender classes, routing by repository, the head that only moves forward, append
//! retries, the further try after an unanswered append, the drain deadline and a recreated
//! store, the plane event appender's retries, the installation hook with its own retries, and
//! the revocation hook, which only a revoked grant on the sign-in App's path awaits, the
//! membership hook, which only a membership change on that path awaits, and the
//! `availability.item_changed` that follows an item's labels, assignees or state on every path.

#![cfg(test)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::permissions::FakePermissions;
use mintswarm_core::testing::project::{parts, record};
use mintswarm_core::watch::{
    APPEND_ALLOWANCE, APPEND_RETRY_FOR, APPEND_RETRY_INTERVAL, AVAILABILITY_ITEM_CHANGED_KIND,
    AppendOutcome, Cursor, ECHO_ATTRIBUTE, EchoDelivery, EchoLink, EchoLinks, Filter, Ingest,
    IngestError, InstallationChanges, MembershipChange, MembershipChanged, MemoryWatchLog,
    Normalised, Page, PlaneEvent, ProjectSenders, Pruned, Retention, Senders, StoreFailure,
    UNMATCHED, WEBHOOK_KIND, WatchLog, appender, authorisation_revoked, follow_head,
    installation_change,
};
use mintswarm_domain::ids::ActionId;
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_proto::watch::v1::{ActorClass, ItemKind, WatchEvent, WatchFilter, watch_event};
use serde_json::json;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

/// A store error of a chosen class.
#[derive(Debug, thiserror::Error)]
#[error("a scripted store error")]
struct Scripted(StoreFailure);

/// A [`MemoryWatchLog`] whose appends and head reads first fail with the scripted classes, each
/// scripted append failure after the time scripted with it, and whose appends never complete
/// when `hangs` is set.
#[derive(Default)]
struct ScriptedLog {
    inner: MemoryWatchLog,
    append_failures: Mutex<VecDeque<StoreFailure>>,
    append_takes: Mutex<VecDeque<Duration>>,
    head_failures: Mutex<VecDeque<StoreFailure>>,
    hangs: bool,
}

impl ScriptedLog {
    fn failing_appends(failures: impl IntoIterator<Item = StoreFailure>) -> Self {
        Self {
            append_failures: Mutex::new(failures.into_iter().collect()),
            ..Self::default()
        }
    }

    /// Appends that fail with each class after its time.
    fn slow_failing_appends(failures: impl IntoIterator<Item = (Duration, StoreFailure)>) -> Self {
        let (takes, failures): (VecDeque<_>, VecDeque<_>) = failures.into_iter().unzip();
        Self {
            append_failures: Mutex::new(failures),
            append_takes: Mutex::new(takes),
            ..Self::default()
        }
    }

    /// How many scripted append failures are left.
    fn appends_left(&self) -> usize {
        self.append_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn failing_heads(failures: impl IntoIterator<Item = StoreFailure>) -> Self {
        Self {
            head_failures: Mutex::new(failures.into_iter().collect()),
            ..Self::default()
        }
    }
}

fn next(failures: &Mutex<VecDeque<StoreFailure>>) -> Option<StoreFailure> {
    failures
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop_front()
}

fn inner<T>(result: Result<T, mintswarm_core::watch::WatchError>) -> Result<T, Scripted> {
    result.map_err(|_| Scripted(StoreFailure::Permanent))
}

impl WatchLog for ScriptedLog {
    type Error = Scripted;

    fn failure(error: &Scripted) -> StoreFailure {
        error.0
    }

    async fn append(
        &self,
        event: WatchEvent,
        payload: Vec<u8>,
        delivery: Option<String>,
        at: SystemTime,
    ) -> Result<AppendOutcome, Scripted> {
        if self.hangs {
            std::future::pending::<()>().await;
        }
        if let Some(failure) = next(&self.append_failures) {
            let takes = self
                .append_takes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            if let Some(takes) = takes {
                tokio::time::sleep(takes).await;
            }
            return Err(Scripted(failure));
        }
        inner(self.inner.append(event, payload, delivery, at).await)
    }

    fn epoch(&self) -> Uuid {
        self.inner.epoch()
    }

    async fn read_after(
        &self,
        after: Option<Cursor>,
        filter: &Filter,
        limit: usize,
        include_payload: bool,
    ) -> Result<Page, Scripted> {
        inner(
            self.inner
                .read_after(after, filter, limit, include_payload)
                .await,
        )
    }

    async fn head(&self) -> Result<Option<Cursor>, Scripted> {
        if let Some(failure) = next(&self.head_failures) {
            return Err(Scripted(failure));
        }
        inner(self.inner.head().await)
    }

    async fn oldest(&self) -> Result<Option<Cursor>, Scripted> {
        inner(self.inner.oldest().await)
    }

    async fn prune(&self, retention: &Retention, now: SystemTime) -> Result<Pruned, Scripted> {
        inner(self.inner.prune(retention, now).await)
    }
}

const KEEPER: &str = "mintswarm-dev-keeper[bot]";

/// Senders with no trusted author and the keeper as the plane's own login.
fn senders() -> Senders {
    Senders::new(&Trust::default(), vec![Login(KEEPER.to_owned())])
}

/// The routes of one project whose code repository and tracker are `owner/name`, the repository
/// of every [`body`].
fn routes() -> ProjectRoutes {
    ProjectRoutes::new(&[record("project", &[("owner/name", "main")], "owner/name")])
        .expect("one project")
}

/// A head watch and the ingest over `store` that moves it.
fn ingest<S: WatchLog>(store: &Arc<S>) -> (Ingest<S>, watch::Receiver<Option<Cursor>>) {
    let (head, watched) = watch::channel(None);
    let ingest = Ingest::new(
        Arc::clone(store),
        Arc::new(head),
        ProjectSenders::new(senders(), routes()),
    );
    (ingest, watched)
}

/// An `issue_comment` body sent by `login`, of GitHub type `kind`.
fn body(login: &str, kind: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "action": "created",
        "sender": { "login": login, "type": kind },
        "repository": { "full_name": "owner/name" },
    }))
    .expect("the body serialises")
}

async fn deliver<S: WatchLog>(
    ingest: &Ingest<S>,
    delivery: &str,
    deadline: Option<Instant>,
) -> Result<AppendOutcome, IngestError<S::Error>> {
    ingest
        .ingest(
            delivery,
            "issue_comment",
            body("someone", "User"),
            SystemTime::now(),
            deadline,
        )
        .await
}

fn webhooks() -> Filter {
    Filter::new(WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter")
}

#[tokio::test]
async fn self_logins_are_self_and_others_are_person_or_app() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, _head) = ingest(&store);
    let senders = [
        (KEEPER, "Bot"),
        ("Mintswarm-Dev-Keeper[bot]", "Bot"),
        ("someone", "User"),
        ("other-app[bot]", "Bot"),
    ];
    for (n, (login, kind)) in senders.iter().enumerate() {
        ingest
            .ingest(
                &format!("d-{n}"),
                "issue_comment",
                body(login, kind),
                SystemTime::now(),
                None,
            )
            .await
            .expect("the delivery is stored");
    }
    let page = store
        .read_after(None, &webhooks(), 10, false)
        .await
        .expect("the store reads");
    let classes: Vec<i32> = page
        .events
        .iter()
        .map(|event| event.actor.as_ref().expect("an actor").class)
        .collect();
    let expected = [
        ActorClass::Self_,
        ActorClass::Self_,
        ActorClass::Person,
        ActorClass::App,
    ];
    assert_eq!(classes, expected.map(i32::from));
}

#[tokio::test]
async fn a_duplicate_leaves_the_head_and_the_head_never_moves_back() {
    let store = Arc::new(MemoryWatchLog::new());
    let (head, watched) = watch::channel(None);
    let head = Arc::new(head);
    let ingest = Ingest::new(
        Arc::clone(&store),
        Arc::clone(&head),
        ProjectSenders::new(senders(), routes()),
    );

    let Ok(AppendOutcome::Appended(first)) = deliver(&ingest, "d-1", None).await else {
        panic!("the first delivery is stored");
    };
    let first = Cursor::new(store.epoch(), first).expect("a cursor");
    assert_eq!(*watched.borrow(), Some(first));
    assert_eq!(
        deliver(&ingest, "d-1", None).await.expect("a duplicate"),
        AppendOutcome::Duplicate
    );
    assert_eq!(*watched.borrow(), Some(first));

    // A head another instance moved further on stays where it is.
    let far = Cursor::new(
        store.epoch(),
        Uuid::from_u128(first.id().as_u128() + (1 << 100)),
    )
    .expect("a later cursor");
    head.send_replace(Some(far));
    deliver(&ingest, "d-2", None).await.expect("stored");
    assert_eq!(*watched.borrow(), Some(far));
}

#[tokio::test(start_paused = true)]
async fn a_retry_error_is_retried_every_second() {
    let store = Arc::new(ScriptedLog::failing_appends([
        StoreFailure::Retry,
        StoreFailure::Retry,
    ]));
    let (ingest, watched) = ingest(&store);
    let started = Instant::now();
    let outcome = deliver(&ingest, "d-1", None).await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    assert!(watched.borrow().is_some(), "the head moved");
}

#[tokio::test(start_paused = true)]
async fn retries_stop_after_thirty_seconds() {
    let store = Arc::new(ScriptedLog::failing_appends([StoreFailure::Retry; 100]));
    let (ingest, _head) = ingest(&store);
    let started = Instant::now();
    let outcome = deliver(&ingest, "d-1", None).await;
    assert!(matches!(outcome, Err(IngestError::Store(_))), "{outcome:?}");
    assert_eq!(started.elapsed(), APPEND_RETRY_FOR);
}

/// A first try that got no answer after `took`, longer than the retry window, and then none.
fn one_slow_unanswered(took: Duration) -> ScriptedLog {
    ScriptedLog::slow_failing_appends([(took, StoreFailure::Unanswered)])
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_append_is_tried_again_after_the_window() {
    let store = Arc::new(one_slow_unanswered(Duration::from_secs(40)));
    let (ingest, watched) = ingest(&store);
    let started = Instant::now();
    let outcome = deliver(&ingest, "d-1", None).await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(started.elapsed(), Duration::from_secs(41));
    assert!(watched.borrow().is_some(), "the head moved");
}

#[tokio::test(start_paused = true)]
async fn unanswered_appends_get_one_try_past_the_window() {
    let store = Arc::new(ScriptedLog::failing_appends(
        [StoreFailure::Unanswered; 100],
    ));
    let (ingest, _head) = ingest(&store);
    let started = Instant::now();
    let outcome = deliver(&ingest, "d-1", None).await;
    assert!(matches!(outcome, Err(IngestError::Store(_))), "{outcome:?}");
    assert_eq!(started.elapsed(), APPEND_RETRY_FOR + Duration::from_secs(1));
    // One try a second within the window, its last at its end, and one try past it.
    let tries = APPEND_RETRY_FOR.as_secs() + 2;
    assert_eq!(
        store.appends_left(),
        100 - usize::try_from(tries).expect("small")
    );
}

#[tokio::test(start_paused = true)]
async fn a_deadline_ends_the_further_try() {
    let store = Arc::new(one_slow_unanswered(Duration::from_secs(40)));
    let (ingest, _head) = ingest(&store);
    let deadline = Instant::now() + Duration::from_millis(40_500);
    let outcome = deliver(&ingest, "d-1", Some(deadline)).await;
    assert!(
        matches!(outcome, Err(IngestError::Undrained)),
        "{outcome:?}"
    );
    assert_eq!(Instant::now(), deadline);
    assert_eq!(store.appends_left(), 0);
    assert_eq!(store.inner.head().await.expect("the store reads"), None);
}

#[tokio::test(start_paused = true)]
async fn the_plane_event_appender_tries_an_unanswered_append_again() {
    let event = || PlaneEvent {
        event: WatchEvent {
            kind: "plane.test".to_owned(),
            ..WatchEvent::default()
        },
        delivery: "plane.test:1".to_owned(),
    };
    let slow = Arc::new(one_slow_unanswered(Duration::from_secs(40)));
    let started = Instant::now();
    let outcome = appender(Arc::clone(&slow))(event()).await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(started.elapsed(), Duration::from_secs(41));

    let silent = Arc::new(ScriptedLog::failing_appends(
        [StoreFailure::Unanswered; 100],
    ));
    let started = Instant::now();
    let outcome = appender(Arc::clone(&silent))(event()).await;
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(started.elapsed(), APPEND_RETRY_FOR + Duration::from_secs(1));
    let tries = APPEND_RETRY_FOR.as_secs() + 2;
    assert_eq!(
        silent.appends_left(),
        100 - usize::try_from(tries).expect("small")
    );
}

#[tokio::test(start_paused = true)]
async fn retries_end_as_undrained_at_the_deadline() {
    let store = Arc::new(ScriptedLog::failing_appends([StoreFailure::Retry; 100]));
    let (ingest, _head) = ingest(&store);
    let started = Instant::now();
    let deadline = started + Duration::from_millis(4500);
    let outcome = deliver(&ingest, "d-1", Some(deadline)).await;
    assert!(
        matches!(outcome, Err(IngestError::Undrained)),
        "{outcome:?}"
    );
    assert_eq!(Instant::now(), deadline);
}

#[tokio::test]
async fn a_permanent_or_recreated_error_is_not_retried() {
    for (failure, recreated) in [
        (StoreFailure::Permanent, false),
        (StoreFailure::Recreated, true),
    ] {
        let store = Arc::new(ScriptedLog::failing_appends([failure]));
        let (ingest, watched) = ingest(&store);
        let outcome = deliver(&ingest, "d-1", None).await;
        assert_eq!(
            matches!(outcome, Err(IngestError::Recreated(_))),
            recreated,
            "{outcome:?}"
        );
        assert!(outcome.is_err());
        assert!(watched.borrow().is_none(), "the head stays");
    }
}

#[tokio::test(start_paused = true)]
async fn an_append_that_never_completes_is_undrained_at_the_deadline() {
    let store = Arc::new(ScriptedLog {
        hangs: true,
        ..ScriptedLog::default()
    });
    let (ingest, _head) = ingest(&store);
    let deadline = Instant::now() + Duration::from_secs(7);
    let outcome = deliver(&ingest, "d-1", Some(deadline)).await;
    assert!(
        matches!(outcome, Err(IngestError::Undrained)),
        "{outcome:?}"
    );
    assert_eq!(Instant::now(), deadline);
}

#[tokio::test(start_paused = true)]
async fn follow_head_picks_up_another_ingest_and_reports_only_transitions() {
    let store = Arc::new(ScriptedLog::failing_heads([
        StoreFailure::Retry,
        StoreFailure::Retry,
    ]));
    let (head, mut watched) = watch::channel(None);
    let reports = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reports);
    let follower = tokio::spawn(follow_head(
        Arc::clone(&store),
        Arc::new(head),
        Duration::from_secs(1),
        move |error: Option<&Scripted>| {
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error.is_some());
        },
    ));

    let (other, _) = ingest(&store);
    let Ok(AppendOutcome::Appended(id)) = deliver(&other, "d-1", None).await else {
        panic!("the other instance stores the delivery");
    };
    watched
        .changed()
        .await
        .expect("the follower moves the head");
    let expected = Cursor::new(store.epoch(), id).expect("a cursor");
    assert_eq!(*watched.borrow(), Some(expected));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(*reports.lock().expect("unpoisoned"), [true, false]);
    follower.abort();
}

#[tokio::test(start_paused = true)]
async fn follow_head_returns_a_recreated_error() {
    let store = Arc::new(ScriptedLog::failing_heads([
        StoreFailure::Retry,
        StoreFailure::Recreated,
    ]));
    let (head, _watched) = watch::channel(None);
    let ended = follow_head(store, Arc::new(head), Duration::from_secs(1), |_| {}).await;
    assert!(
        matches!(ended, Err(Scripted(StoreFailure::Recreated))),
        "{ended:?}"
    );
}

/// Project `widgets`: code repository `acme/widgets`, tracker `acme/issues`, and its settings
/// location on `acme/settings`, which is neither.
fn widgets() -> ProjectRecord {
    let mut parts = parts("widgets", &[("acme/widgets", "main")], "acme/issues");
    parts
        .settings
        .as_mut()
        .expect("a settings location")
        .repository = "acme/settings".to_owned();
    ProjectRecord::new(parts).expect("a valid record")
}

/// An `issue_comment` body on `repository` sent by the user `login`.
fn body_on(repository: &str, login: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "action": "created",
        "sender": { "login": login, "type": "User" },
        "repository": { "full_name": repository },
    }))
    .expect("the body serialises")
}

/// Ingest over `store` with the routes of [`widgets`], whose trust names `alice`.
fn widgets_ingest<S: WatchLog>(store: &Arc<S>) -> Ingest<S> {
    let record = widgets();
    let senders = ProjectSenders::new(
        senders(),
        ProjectRoutes::new(std::slice::from_ref(&record)).expect("one project"),
    );
    let trust = Trust {
        authors: vec![Login("alice".to_owned())],
        ..Trust::default()
    };
    senders.set(record.id(), &trust, TrustPermission::Off);
    let (head, _) = watch::channel(None);
    Ingest::new(Arc::clone(store), Arc::new(head), senders)
}

#[tokio::test]
async fn an_event_from_a_location_repository_routes_to_its_project() {
    let store = Arc::new(MemoryWatchLog::new());
    let ingest = widgets_ingest(&store);
    let outcome = ingest
        .ingest(
            "d-1",
            "issue_comment",
            body_on("Acme/Settings", "alice"),
            SystemTime::now(),
            None,
        )
        .await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    let page = store
        .read_after(None, &webhooks(), 10, false)
        .await
        .expect("the store reads");
    let classes: Vec<i32> = page
        .events
        .iter()
        .map(|event| event.actor.as_ref().expect("an actor").class)
        .collect();
    assert_eq!(
        classes,
        [i32::from(ActorClass::Maintainer)],
        "classed by the project's trust"
    );
}

#[tokio::test]
async fn ingest_classes_the_sender_by_permission_when_no_authors_are_listed() {
    let record = widgets();
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .with("reader", Some(RepoRole::Read));
    let senders = ProjectSenders::new(
        senders(),
        ProjectRoutes::new(std::slice::from_ref(&record)).expect("one project"),
    )
    .with_permissions(source.shared(), std::slice::from_ref(&record));
    senders.set(record.id(), &Trust::default(), TrustPermission::Write);
    let store = Arc::new(MemoryWatchLog::new());
    let (head, _) = watch::channel(None);
    let ingest = Ingest::new(Arc::clone(&store), Arc::new(head), senders);
    for (delivery, login) in [("d-1", "writer"), ("d-2", "reader")] {
        let outcome = ingest
            .ingest(
                delivery,
                "issue_comment",
                body_on("acme/issues", login),
                SystemTime::now(),
                None,
            )
            .await;
        assert!(
            matches!(outcome, Ok(AppendOutcome::Appended(_))),
            "{outcome:?}"
        );
    }
    let page = store
        .read_after(None, &webhooks(), 10, false)
        .await
        .expect("the store reads");
    let classes: Vec<i32> = page
        .events
        .iter()
        .map(|event| event.actor.as_ref().expect("an actor").class)
        .collect();
    assert_eq!(
        classes,
        [
            i32::from(ActorClass::Maintainer),
            i32::from(ActorClass::Person)
        ],
        "classed by the permission on the tracking tracker"
    );
}

#[tokio::test(start_paused = true)]
async fn a_delivery_whose_lookup_a_stop_cuts_is_stored_with_the_sender_unknown() {
    let record = widgets();
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .delayed(Duration::from_secs(60));
    let senders = ProjectSenders::new(
        senders(),
        ProjectRoutes::new(std::slice::from_ref(&record)).expect("one project"),
    )
    .with_permissions(source.shared(), std::slice::from_ref(&record));
    senders.set(record.id(), &Trust::default(), TrustPermission::Write);
    let store = Arc::new(MemoryWatchLog::new());
    let (head, _) = watch::channel(None);
    let (mark, stop) = watch::channel(None);
    let ingest = Ingest::new(Arc::clone(&store), Arc::new(head), senders).with_stop(stop);
    let started = Instant::now();
    let deadline = started + Duration::from_secs(3);
    let stopping = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        mark.send_replace(Some(deadline));
    };
    let (outcome, ()) = tokio::join!(
        ingest.ingest(
            "d-1",
            "issue_comment",
            body_on("acme/issues", "writer"),
            SystemTime::now(),
            None,
        ),
        stopping
    );
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(3) - APPEND_ALLOWANCE,
        "the lookup ended the append allowance before the stop's deadline"
    );
    let page = store
        .read_after(None, &webhooks(), 10, false)
        .await
        .expect("the store reads");
    let classes: Vec<i32> = page
        .events
        .iter()
        .map(|event| event.actor.as_ref().expect("an actor").class)
        .collect();
    assert_eq!(
        classes,
        [i32::from(ActorClass::Person)],
        "the sender is unknown"
    );
}

#[tokio::test]
async fn an_event_from_an_unknown_repository_is_refused_and_not_stored() {
    let store = Arc::new(MemoryWatchLog::new());
    let ingest = widgets_ingest(&store);
    let outcome = ingest
        .ingest(
            "d-1",
            "issue_comment",
            body_on("acme/unknown", "alice"),
            SystemTime::now(),
            None,
        )
        .await;
    assert!(
        matches!(&outcome, Err(IngestError::Unrouted { repository }) if repository == "acme/unknown"),
        "{outcome:?}"
    );
    assert_eq!(store.head().await.expect("the store reads"), None);
}

#[tokio::test]
async fn an_event_without_a_repository_is_stored() {
    let store = Arc::new(MemoryWatchLog::new());
    let ingest = widgets_ingest(&store);
    let ping = serde_json::to_vec(&json!({ "zen": "Keep it simple." })).expect("serialises");
    let outcome = ingest
        .ingest("d-1", "ping", ping, SystemTime::now(), None)
        .await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
}

/// What a hand-off was given: each call's project and delivery id, with its raw payload.
type Handed = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

/// `ingest` with a hand-off that records each call in the returned list.
fn handing<S: WatchLog>(ingest: Ingest<S>) -> (Ingest<S>, Handed) {
    let handed: Handed = Arc::default();
    let record = Arc::clone(&handed);
    let ingest = ingest.with_hand_off(Arc::new(move |project, delivery: &Normalised| {
        record.lock().unwrap_or_else(PoisonError::into_inner).push((
            project.0.clone(),
            match &delivery.event.body {
                Some(watch_event::Body::GithubWebhook(webhook)) => webhook.delivery.clone(),
                _ => String::new(),
            },
            delivery.payload.clone(),
        ));
    }));
    (ingest, handed)
}

#[tokio::test]
async fn a_stored_or_duplicate_delivery_of_a_routed_project_is_handed_off() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, handed) = handing(widgets_ingest(&store));
    let body = body_on("acme/widgets", "alice");
    for _ in 0..2 {
        ingest
            .ingest(
                "d-1",
                "issue_comment",
                body.clone(),
                SystemTime::now(),
                None,
            )
            .await
            .expect("the delivery is stored or a duplicate");
    }
    let handed = handed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let project = widgets().id().0.clone();
    assert_eq!(
        handed,
        [
            (project.clone(), "d-1".to_owned(), body.clone()),
            (project, "d-1".to_owned(), body)
        ]
    );
}

/// A `push` body moving `main` of `repository`.
fn push_on(repository: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "ref": "refs/heads/main",
        "sender": { "login": "alice", "type": "User" },
        "repository": { "full_name": repository },
    }))
    .expect("the body serialises")
}

#[tokio::test]
async fn a_stored_push_of_a_routed_project_reaches_the_settings_push_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let pushed: Handed = Arc::default();
    let record = Arc::clone(&pushed);
    let ingest = widgets_ingest(&store).with_settings_pushes(Arc::new(
        move |project, delivery: &Normalised| {
            record.lock().unwrap_or_else(PoisonError::into_inner).push((
                project.0.clone(),
                match &delivery.event.body {
                    Some(watch_event::Body::GithubWebhook(webhook)) => webhook.delivery.clone(),
                    _ => String::new(),
                },
                delivery.payload.clone(),
            ));
        },
    ));
    let push = push_on("acme/settings");
    ingest
        .ingest("d-1", "push", push.clone(), SystemTime::now(), None)
        .await
        .expect("the push is stored");
    ingest
        .ingest(
            "d-2",
            "issues",
            body_on("acme/settings", "alice"),
            SystemTime::now(),
            None,
        )
        .await
        .expect("the delivery is stored");
    let unrouted = ingest
        .ingest(
            "d-3",
            "push",
            push_on("acme/unknown"),
            SystemTime::now(),
            None,
        )
        .await;
    assert!(
        matches!(unrouted, Err(IngestError::Unrouted { .. })),
        "{unrouted:?}"
    );
    let pushed = pushed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(
        pushed,
        [(widgets().id().0.clone(), "d-1".to_owned(), push)],
        "only the routed push reaches the hook, once"
    );
}

#[tokio::test]
async fn an_unrouted_unaddressed_or_failed_delivery_is_not_handed_off() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, handed) = handing(widgets_ingest(&store));
    let unknown = ingest
        .ingest(
            "d-1",
            "issue_comment",
            body_on("acme/unknown", "alice"),
            SystemTime::now(),
            None,
        )
        .await;
    assert!(
        matches!(unknown, Err(IngestError::Unrouted { .. })),
        "{unknown:?}"
    );
    let ping = serde_json::to_vec(&json!({ "zen": "Keep it simple." })).expect("serialises");
    ingest
        .ingest("d-2", "ping", ping, SystemTime::now(), None)
        .await
        .expect("a ping is stored");
    assert!(
        handed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    );

    let failing = Arc::new(ScriptedLog::failing_appends([StoreFailure::Permanent]));
    let (ingest, handed) = handing(widgets_ingest(&failing));
    let failed = ingest
        .ingest(
            "d-3",
            "issue_comment",
            body_on("acme/widgets", "alice"),
            SystemTime::now(),
            None,
        )
        .await;
    assert!(matches!(failed, Err(IngestError::Store(_))), "{failed:?}");
    assert!(
        handed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    );
}

#[tokio::test]
async fn a_click_delivery_stores_the_delivery_and_its_facts_only() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, _head) = ingest(&store);
    let click = serde_json::to_vec(&json!({
        "action": "requested_action",
        "check_run": {
            "name": "mintswarm/review",
            "app": { "slug": "mintswarm-dev-keeper" },
            "head_sha": "0123456789abcdef0123456789abcdef01234567",
            "external_id": "run-1",
            "pull_requests": [{ "number": 7 }],
        },
        "requested_action": { "identifier": "rerun" },
        "sender": { "login": "someone", "type": "User" },
        "repository": { "full_name": "owner/name" },
    }))
    .expect("the body serialises");
    let outcome = ingest
        .ingest("d-1", "check_run", click.clone(), SystemTime::now(), None)
        .await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    let page = store
        .read_after(None, &webhooks(), 10, true)
        .await
        .expect("the store reads");
    assert_eq!(page.events.len(), 1);
    let event = &page.events[0];
    let Some(watch_event::Body::GithubWebhook(webhook)) = &event.body else {
        panic!("a github.webhook body");
    };
    assert_eq!(webhook.payload, click);
    assert_eq!(
        event
            .attributes
            .get("action_identifier")
            .map(String::as_str),
        Some("rerun")
    );
    let head = store.head().await.expect("the store reads");
    assert!(head.is_some());
    assert_eq!(store.oldest().await.expect("the store reads"), head);
}

/// An installation event's payload for `action` on installation `id`.
fn installation_body(action: &str, id: u64) -> serde_json::Value {
    json!({
        "action": action,
        "installation": { "id": id, "app_id": 3003, "account": { "login": "acme" } },
        "sender": { "login": "someone", "type": "User" },
    })
}

#[test]
fn the_seven_r14_event_and_action_pairs_name_their_installation() {
    for (event, action) in [
        ("installation", "created"),
        ("installation", "deleted"),
        ("installation", "suspend"),
        ("installation", "unsuspend"),
        ("installation", "new_permissions_accepted"),
        ("installation_repositories", "added"),
        ("installation_repositories", "removed"),
    ] {
        assert_eq!(
            installation_change(event, &installation_body(action, 9001)),
            Some(9001),
            "{event} {action}"
        );
    }
}

#[test]
fn other_events_and_actions_are_no_installation_change() {
    assert_eq!(
        installation_change("ping", &json!({ "zen": "Keep it simple." })),
        None
    );
    assert_eq!(
        installation_change("installation", &installation_body("transferred", 9001)),
        None
    );
    assert_eq!(
        installation_change("issues", &installation_body("created", 9001)),
        None
    );
    assert_eq!(
        installation_change("installation", &json!({ "action": "created" })),
        None
    );
}

/// The calls a hook was given, and how many of its first calls fail.
#[derive(Default)]
struct HookCalls {
    calls: Mutex<Vec<u64>>,
    failures: Mutex<usize>,
}

impl HookCalls {
    fn failing(failures: usize) -> Arc<Self> {
        Arc::new(Self {
            failures: Mutex::new(failures),
            ..Self::default()
        })
    }

    fn calls(&self) -> Vec<u64> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The hook recording into `calls`.
    fn hook(calls: &Arc<Self>) -> InstallationChanges {
        let calls = Arc::clone(calls);
        Arc::new(move |id| {
            let calls = Arc::clone(&calls);
            Box::pin(async move {
                calls
                    .calls
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(id);
                let mut failures = calls
                    .failures
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if *failures > 0 {
                    *failures -= 1;
                    Err("a scripted drop failure".to_owned())
                } else {
                    Ok(())
                }
            })
        })
    }
}

/// Delivers an installation event of `action` on installation 9001 through `ingest`.
async fn deliver_installation<S: WatchLog>(
    ingest: &Ingest<S>,
    delivery: &str,
    event: &str,
    action: &str,
) -> Result<AppendOutcome, IngestError<S::Error>> {
    let body = serde_json::to_vec(&installation_body(action, 9001)).expect("serialises");
    ingest
        .ingest(delivery, event, body, SystemTime::now(), None)
        .await
}

#[tokio::test]
async fn a_stored_or_duplicate_installation_change_awaits_the_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(0);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_installation_changes(HookCalls::hook(&calls));
    for _ in 0..2 {
        deliver_installation(&ingest, "d-1", "installation", "new_permissions_accepted")
            .await
            .expect("stored or a duplicate");
    }
    deliver_installation(&ingest, "d-2", "installation_repositories", "removed")
        .await
        .expect("stored");
    assert_eq!(calls.calls(), [9001, 9001, 9001]);
}

#[tokio::test]
async fn a_ping_or_an_unlisted_installation_action_calls_no_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(0);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_installation_changes(HookCalls::hook(&calls));
    let ping = serde_json::to_vec(&json!({ "zen": "Keep it simple." })).expect("serialises");
    ingest
        .ingest("d-1", "ping", ping, SystemTime::now(), None)
        .await
        .expect("a ping is stored");
    deliver_installation(&ingest, "d-2", "installation", "transferred")
        .await
        .expect("stored");
    assert!(calls.calls().is_empty());
}

#[tokio::test]
async fn a_failed_append_calls_no_hook() {
    let store = Arc::new(ScriptedLog::failing_appends([StoreFailure::Permanent]));
    let calls = HookCalls::failing(0);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_installation_changes(HookCalls::hook(&calls));
    let outcome = deliver_installation(&ingest, "d-1", "installation", "suspend").await;
    assert!(matches!(outcome, Err(IngestError::Store(_))), "{outcome:?}");
    assert!(calls.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_hook_that_fails_once_is_retried_a_second_later() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(1);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_installation_changes(HookCalls::hook(&calls));
    let started = Instant::now();
    let outcome = deliver_installation(&ingest, "d-1", "installation", "deleted").await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(calls.calls(), [9001, 9001]);
    assert_eq!(started.elapsed(), APPEND_RETRY_INTERVAL);
}

#[tokio::test(start_paused = true)]
async fn a_hook_that_keeps_failing_is_given_up_and_the_delivery_stays_appended() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(usize::MAX);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_installation_changes(HookCalls::hook(&calls));
    let started = Instant::now();
    let outcome = deliver_installation(&ingest, "d-1", "installation", "unsuspend").await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(started.elapsed(), APPEND_RETRY_FOR);
    let tries = APPEND_RETRY_FOR.as_secs() / APPEND_RETRY_INTERVAL.as_secs() + 1;
    assert_eq!(calls.calls().len(), usize::try_from(tries).expect("small"));
}

#[tokio::test(start_paused = true)]
async fn the_hook_is_tried_after_an_append_that_used_its_whole_window() {
    let store = Arc::new(ScriptedLog::slow_failing_appends([(
        APPEND_RETRY_FOR + Duration::from_secs(5),
        StoreFailure::Unanswered,
    )]));
    let calls = HookCalls::failing(0);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_installation_changes(HookCalls::hook(&calls));
    let outcome = deliver_installation(&ingest, "d-1", "installation", "created").await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(calls.calls(), [9001]);
}

/// A `github_app_authorization` payload of `action` sent by GitHub user `id`.
fn authorisation_body(action: &str, id: u64) -> serde_json::Value {
    json!({
        "action": action,
        "sender": { "id": id, "login": "person", "type": "User" },
    })
}

/// Delivers a `github_app_authorization` delivery with `payload` through `ingest`, from the App
/// `app`, or of no known App with `None`.
async fn deliver_authorisation<S: WatchLog>(
    ingest: &Ingest<S>,
    app: Option<AppRole>,
    delivery: &str,
    payload: &serde_json::Value,
) -> Result<AppendOutcome, IngestError<S::Error>> {
    let body = serde_json::to_vec(payload).expect("serialises");
    let event = "github_app_authorization";
    match app {
        Some(app) => {
            ingest
                .ingest_from(app, delivery, event, body, SystemTime::now(), None)
                .await
        }
        None => {
            ingest
                .ingest(delivery, event, body, SystemTime::now(), None)
                .await
        }
    }
}

#[test]
fn a_revoked_grant_names_its_sender() {
    let revoked = authorisation_body("revoked", 1_000_001);
    assert_eq!(
        authorisation_revoked("github_app_authorization", &revoked),
        Some(1_000_001)
    );
    assert_eq!(authorisation_revoked("installation", &revoked), None);
    assert_eq!(
        authorisation_revoked(
            "github_app_authorization",
            &authorisation_body("granted", 1_000_001)
        ),
        None
    );
    assert_eq!(
        authorisation_revoked(
            "github_app_authorization",
            &json!({ "action": "revoked", "sender": { "login": "person" } })
        ),
        None
    );
    assert_eq!(
        authorisation_revoked("github_app_authorization", &json!({ "action": "revoked" })),
        None
    );
}

#[tokio::test]
async fn a_stored_or_duplicate_revoked_grant_from_the_envoy_awaits_the_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(0);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_authorisation_revoked(HookCalls::hook(&calls));
    let revoked = authorisation_body("revoked", 1_000_001);
    let first = deliver_authorisation(&ingest, Some(AppRole::SignIn), "d-1", &revoked)
        .await
        .expect("stored");
    assert!(matches!(first, AppendOutcome::Appended(_)), "{first:?}");
    let again = deliver_authorisation(&ingest, Some(AppRole::SignIn), "d-1", &revoked)
        .await
        .expect("a duplicate");
    assert_eq!(again, AppendOutcome::Duplicate);
    assert_eq!(calls.calls(), [1_000_001, 1_000_001]);
}

#[tokio::test]
async fn a_revoked_grant_from_another_app_or_no_app_calls_no_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(0);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_authorisation_revoked(HookCalls::hook(&calls));
    let revoked = authorisation_body("revoked", 1_000_001);
    for (delivery, app) in [
        ("d-1", Some(AppRole::Keeper)),
        ("d-2", Some(AppRole::Bee)),
        ("d-3", None),
    ] {
        let outcome = deliver_authorisation(&ingest, app, delivery, &revoked).await;
        assert!(
            matches!(outcome, Ok(AppendOutcome::Appended(_))),
            "stored all the same: {outcome:?}"
        );
    }
    assert!(calls.calls().is_empty());
}

#[tokio::test]
async fn another_action_or_no_sender_id_calls_no_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(0);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_authorisation_revoked(HookCalls::hook(&calls));
    let unnamed = json!({ "action": "revoked", "sender": { "login": "person" } });
    for (delivery, payload) in [
        ("d-1", authorisation_body("granted", 1_000_001)),
        ("d-2", unnamed),
    ] {
        deliver_authorisation(&ingest, Some(AppRole::SignIn), delivery, &payload)
            .await
            .expect("stored");
    }
    assert!(calls.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_revocation_hook_that_keeps_failing_is_given_up_and_the_delivery_stays_appended() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(usize::MAX);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_authorisation_revoked(HookCalls::hook(&calls));
    let started = Instant::now();
    let outcome = deliver_authorisation(
        &ingest,
        Some(AppRole::SignIn),
        "d-1",
        &authorisation_body("revoked", 1_000_001),
    )
    .await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Appended(_))),
        "{outcome:?}"
    );
    assert_eq!(started.elapsed(), APPEND_RETRY_FOR);
    let tries = APPEND_RETRY_FOR.as_secs() / APPEND_RETRY_INTERVAL.as_secs() + 1;
    assert_eq!(calls.calls().len(), usize::try_from(tries).expect("small"));
}

#[tokio::test(start_paused = true)]
async fn a_revocation_hook_that_fails_once_is_retried_a_second_later() {
    let store = Arc::new(MemoryWatchLog::new());
    let calls = HookCalls::failing(1);
    let (ingest, _head) = ingest(&store);
    let ingest = ingest.with_authorisation_revoked(HookCalls::hook(&calls));
    let started = Instant::now();
    deliver_authorisation(
        &ingest,
        Some(AppRole::SignIn),
        "d-1",
        &authorisation_body("revoked", 1_000_001),
    )
    .await
    .expect("stored");
    assert_eq!(calls.calls(), [1_000_001, 1_000_001]);
    assert_eq!(started.elapsed(), APPEND_RETRY_INTERVAL);
}

/// The routes of one project serving `mintswarm/mintswarm`, the item fixtures' repository, and
/// `placeholder-org/widgets`, the membership fixtures' repository.
fn fixture_routes() -> ProjectRoutes {
    ProjectRoutes::new(&[record(
        "project",
        &[
            ("mintswarm/mintswarm", "main"),
            ("placeholder-org/widgets", "main"),
        ],
        "mintswarm/mintswarm",
    )])
    .expect("one project")
}

/// A head watch and the ingest over `store` that moves it, routing [`fixture_routes`].
fn fixture_ingest<S: WatchLog>(store: &Arc<S>) -> (Ingest<S>, watch::Receiver<Option<Cursor>>) {
    let (head, watched) = watch::channel(None);
    let ingest = Ingest::new(
        Arc::clone(store),
        Arc::new(head),
        ProjectSenders::new(senders(), fixture_routes()),
    );
    (ingest, watched)
}

/// The bytes of the delivery `tests/fixtures/webhooks/<name>.json`.
fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Delivers `body` of `event` through `ingest`, from the App `app`, or of no known App with
/// `None`.
async fn deliver_from<S: WatchLog>(
    ingest: &Ingest<S>,
    app: Option<AppRole>,
    delivery: &str,
    event: &str,
    body: Vec<u8>,
) -> Result<AppendOutcome, IngestError<S::Error>> {
    match app {
        Some(app) => {
            ingest
                .ingest_from(app, delivery, event, body, SystemTime::now(), None)
                .await
        }
        None => {
            ingest
                .ingest(delivery, event, body, SystemTime::now(), None)
                .await
        }
    }
}

/// The membership changes a hook was given, in order.
type Changes = Arc<Mutex<Vec<MembershipChange>>>;

/// A membership hook recording into `changes`, failing never.
fn membership_hook(changes: &Changes) -> MembershipChanged {
    let changes = Arc::clone(changes);
    Arc::new(move |change| {
        let changes = Arc::clone(&changes);
        Box::pin(async move {
            changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(change);
            Ok(())
        })
    })
}

/// What `changes` holds.
fn recorded(changes: &Changes) -> Vec<MembershipChange> {
    changes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

#[tokio::test]
async fn a_stored_or_duplicate_membership_change_from_the_envoy_awaits_the_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let changes = Changes::default();
    let (ingest, _head) = fixture_ingest(&store);
    let ingest = ingest.with_membership_changes(membership_hook(&changes));
    let removal = MembershipChange::OrganisationRemoval {
        organisation: "placeholder-org".to_owned(),
        user: 1_000_001,
    };
    let team = MembershipChange::Repository {
        repository: "placeholder-org/widgets".to_owned(),
    };
    for (delivery, event, name) in [
        ("d-1", "organization", "organization.member_removed"),
        ("d-1", "organization", "organization.member_removed"),
        ("d-2", "team", "team.added_to_repository"),
    ] {
        deliver_from(
            &ingest,
            Some(AppRole::SignIn),
            delivery,
            event,
            fixture(name),
        )
        .await
        .expect("stored or a duplicate");
    }
    assert_eq!(recorded(&changes), [removal.clone(), removal, team]);
}

#[tokio::test]
async fn a_membership_change_from_another_app_or_no_app_calls_no_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let changes = Changes::default();
    let (ingest, _head) = fixture_ingest(&store);
    let ingest = ingest.with_membership_changes(membership_hook(&changes));
    let mut n = 0;
    for app in [Some(AppRole::Keeper), Some(AppRole::Bee), None] {
        for (event, name) in [
            ("organization", "organization.member_removed"),
            ("team", "team.added_to_repository"),
        ] {
            n += 1;
            let outcome = deliver_from(&ingest, app, &format!("d-{n}"), event, fixture(name)).await;
            assert!(
                matches!(outcome, Ok(AppendOutcome::Appended(_))),
                "stored all the same: {outcome:?}"
            );
        }
    }
    assert!(recorded(&changes).is_empty());
}

#[tokio::test]
async fn an_unread_membership_delivery_calls_no_hook() {
    let store = Arc::new(MemoryWatchLog::new());
    let changes = Changes::default();
    let (ingest, _head) = fixture_ingest(&store);
    let ingest = ingest.with_membership_changes(membership_hook(&changes));
    let mut invited: serde_json::Value =
        serde_json::from_slice(&fixture("organization.member_removed")).expect("JSON");
    invited["action"] = json!("member_invited");
    let body = serde_json::to_vec(&invited).expect("serialises");
    deliver_from(&ingest, Some(AppRole::SignIn), "d-1", "organization", body)
        .await
        .expect("stored");
    assert!(recorded(&changes).is_empty());
}

/// The filter of `availability.item_changed` events.
fn item_changes() -> Filter {
    Filter::new(WatchFilter {
        kinds: vec![AVAILABILITY_ITEM_CHANGED_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter")
}

#[tokio::test]
async fn an_item_change_appends_its_availability_item_changed_and_moves_the_head() {
    let cases = [
        ("issues", "issues.labeled", ItemKind::Issue),
        (
            "pull_request",
            "pull_request.assigned",
            ItemKind::PullRequest,
        ),
        ("pull_request", "pull_request.closed", ItemKind::PullRequest),
    ];
    for (event, name, kind) in cases {
        let store = Arc::new(MemoryWatchLog::new());
        let (ingest, watched) = fixture_ingest(&store);
        let outcome = deliver_from(&ingest, Some(AppRole::Keeper), "d-1", event, fixture(name))
            .await
            .expect("stored");
        let AppendOutcome::Appended(delivered) = outcome else {
            panic!("{name}: {outcome:?}");
        };
        let page = store
            .read_after(None, &item_changes(), 10, false)
            .await
            .expect("the store reads");
        let [changed] = page.events.as_slice() else {
            panic!("{name}: {:?}", page.events);
        };
        let delivered_event = store
            .read_after(None, &webhooks(), 10, false)
            .await
            .expect("the store reads")
            .events
            .into_iter()
            .next()
            .expect("the delivery");
        let from = delivered_event.subject.expect("the delivery's subject");
        let subject = changed.subject.clone().expect("a subject");
        assert_eq!(subject.repository, from.repository, "{name}");
        assert_eq!(subject.repository, "mintswarm/mintswarm", "{name}");
        assert_eq!(subject.number, from.number, "{name}");
        assert_eq!(subject.item_kind, i32::from(kind), "{name}");
        let changed_id = Uuid::parse_str(&changed.id).expect("a UUID");
        assert!(changed_id > delivered, "{name}: after the delivery");
        assert_eq!(
            *watched.borrow(),
            Some(Cursor::new(store.epoch(), changed_id).expect("a cursor")),
            "{name}: the head is at the item change"
        );
    }
}

#[tokio::test]
async fn a_duplicate_item_change_appends_again_and_a_comment_appends_none() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, _head) = fixture_ingest(&store);
    for _ in 0..2 {
        deliver_from(&ingest, None, "d-1", "issues", fixture("issues.labeled"))
            .await
            .expect("stored or a duplicate");
    }
    deliver_from(
        &ingest,
        None,
        "d-2",
        "issue_comment",
        fixture("issue_comment.created"),
    )
    .await
    .expect("stored");
    let page = store
        .read_after(None, &item_changes(), 10, false)
        .await
        .expect("the store reads");
    assert_eq!(page.events.len(), 2, "{:?}", page.events);
}

/// What an echo linking stub was given: each call's project, delivery id, event and receipt
/// time.
type Echoed = Arc<Mutex<Vec<(String, String, String, SystemTime)>>>;

/// `ingest` with an echo linking stub that records each call and answers `answer`.
fn echo_linking<S: WatchLog>(
    ingest: Ingest<S>,
    answer: Result<Option<EchoLink>, String>,
) -> (Ingest<S>, Echoed) {
    let echoed: Echoed = Arc::default();
    let record = Arc::clone(&echoed);
    let hook: EchoLinks = Arc::new(move |delivery: EchoDelivery| {
        record.lock().unwrap_or_else(PoisonError::into_inner).push((
            delivery.project.0.clone(),
            delivery.delivery.clone(),
            delivery.event.clone(),
            delivery.received_at,
        ));
        assert!(
            delivery.payload.get("sender").is_some(),
            "the parsed payload"
        );
        let answer = answer.clone();
        Box::pin(async move { answer })
    });
    (ingest.with_echo_links(hook), echoed)
}

/// The webhook events stored.
async fn stored<S: WatchLog>(store: &S) -> Vec<WatchEvent> {
    store
        .read_after(None, &webhooks(), 10, false)
        .await
        .expect("the store reads")
        .events
}

#[tokio::test]
async fn a_matched_echo_carries_the_action_reference_to_the_store_and_the_hand_off() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, echoed) = echo_linking(
        widgets_ingest(&store),
        Ok(Some(EchoLink::Matched(ActionId("action-1".to_owned())))),
    );
    let linked: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let seen = Arc::clone(&linked);
    let ingest = ingest.with_hand_off(Arc::new(move |_, delivery: &Normalised| {
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(delivery.event.action.as_ref().map(|a| a.action_id.clone()));
    }));
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    ingest
        .ingest(
            "d-1",
            "issue_comment",
            body_on("acme/widgets", "alice"),
            at,
            None,
        )
        .await
        .expect("stored");
    let events = stored(&*store).await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].action.as_ref().map(|a| a.action_id.as_str()),
        Some("action-1")
    );
    assert!(!events[0].attributes.contains_key(ECHO_ATTRIBUTE));
    assert_eq!(
        events[0].actor.as_ref().expect("an actor").class,
        i32::from(ActorClass::Maintainer),
        "classed by the sender's login as before"
    );
    assert_eq!(
        *linked.lock().unwrap_or_else(PoisonError::into_inner),
        [Some("action-1".to_owned())]
    );
    assert_eq!(
        *echoed.lock().unwrap_or_else(PoisonError::into_inner),
        [(
            widgets().id().0.clone(),
            "d-1".to_owned(),
            "issue_comment".to_owned(),
            at
        )]
    );
}

#[tokio::test]
async fn an_unmatched_echo_is_flagged_and_no_answer_leaves_the_event() {
    for (answer, flagged) in [(Some(EchoLink::Unmatched), true), (None, false)] {
        let store = Arc::new(MemoryWatchLog::new());
        let (ingest, _) = echo_linking(widgets_ingest(&store), Ok(answer));
        ingest
            .ingest(
                "d-1",
                "issue_comment",
                body_on("acme/widgets", "bob"),
                SystemTime::now(),
                None,
            )
            .await
            .expect("stored");
        let events = stored(&*store).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, None);
        assert_eq!(
            events[0].attributes.get(ECHO_ATTRIBUTE).map(String::as_str),
            flagged.then_some(UNMATCHED)
        );
        assert_eq!(
            events[0].actor.as_ref().expect("an actor").class,
            i32::from(ActorClass::Person),
            "still the sender's"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_failing_echo_hook_is_retried_and_the_event_appended_with_neither() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, echoed) = echo_linking(widgets_ingest(&store), Err("down".to_owned()));
    let started = Instant::now();
    ingest
        .ingest(
            "d-1",
            "issue_comment",
            body_on("acme/widgets", "alice"),
            SystemTime::now(),
            None,
        )
        .await
        .expect("stored");
    assert!(started.elapsed() >= APPEND_RETRY_FOR - APPEND_RETRY_INTERVAL);
    assert!(echoed.lock().unwrap_or_else(PoisonError::into_inner).len() > 1);
    let events = stored(&*store).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, None);
    assert!(!events[0].attributes.contains_key(ECHO_ATTRIBUTE));
}

#[tokio::test]
async fn the_echo_hook_runs_only_for_routed_deliveries_of_echo_events() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, echoed) = echo_linking(widgets_ingest(&store), Ok(Some(EchoLink::Unmatched)));
    let unrouted = ingest
        .ingest(
            "d-1",
            "issue_comment",
            body_on("acme/unknown", "alice"),
            SystemTime::now(),
            None,
        )
        .await;
    assert!(matches!(unrouted, Err(IngestError::Unrouted { .. })));
    let ping = serde_json::to_vec(&json!({ "zen": "Keep it simple." })).expect("serialises");
    ingest
        .ingest("d-2", "ping", ping, SystemTime::now(), None)
        .await
        .expect("stored");
    let push = serde_json::to_vec(&json!({
        "ref": "refs/heads/main",
        "sender": { "login": "alice", "type": "User" },
        "repository": { "full_name": "acme/widgets" },
    }))
    .expect("serialises");
    ingest
        .ingest("d-3", "push", push, SystemTime::now(), None)
        .await
        .expect("stored");
    assert!(
        echoed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    );
}

#[tokio::test]
async fn a_duplicate_delivery_runs_the_echo_hook_again_and_keeps_the_first_event() {
    let store = Arc::new(MemoryWatchLog::new());
    let (ingest, echoed) = echo_linking(
        widgets_ingest(&store),
        Ok(Some(EchoLink::Matched(ActionId("action-1".to_owned())))),
    );
    let body = body_on("acme/widgets", "alice");
    let first = ingest
        .ingest(
            "d-1",
            "issue_comment",
            body.clone(),
            SystemTime::now(),
            None,
        )
        .await
        .expect("stored");
    assert!(matches!(first, AppendOutcome::Appended(_)));
    let second = ingest
        .ingest("d-1", "issue_comment", body, SystemTime::now(), None)
        .await
        .expect("a duplicate");
    assert!(matches!(second, AppendOutcome::Duplicate), "{second:?}");
    assert_eq!(
        echoed.lock().unwrap_or_else(PoisonError::into_inner).len(),
        2
    );
    let events = stored(&*store).await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].action.as_ref().map(|a| a.action_id.as_str()),
        Some("action-1")
    );
}
