//! Sender classing by the trust permission: [`ProjectSenders::look_up`] reads the permissions
//! of a delivery's sender and body author on the project's tracking tracker, only when no
//! authors are listed, and the [`LookedUp`](super::LookedUp) it gives classes by them in
//! [`normalise`].

use std::time::Duration;

use mintswarm_config::{Trust, TrustPermission};
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_proto::watch::v1::{ActorClass, watch_event};
use serde_json::json;
use tokio::sync::watch;
use tokio::time::Instant;

use super::{APPEND_ALLOWANCE, LOOKUP_BUDGET, ProjectSenders, Senders, normalise};
use crate::projects::ProjectRoutes;
use crate::testing::permissions::FakePermissions;
use crate::testing::project::record;

/// The tracker of `widgets`, which is also its code repository.
const WIDGETS: &str = "acme/widgets";

/// A code repository of `gadgets`, whose tracker is `acme/gadget-issues`.
const GADGETS: &str = "acme/gadgets";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

/// A table over `widgets` and `gadgets`, reading permissions from `source`, with each
/// project's trust listing `authors` and trust permission `permission`.
fn table(
    source: &FakePermissions,
    authors: &[&str],
    permission: TrustPermission,
) -> ProjectSenders {
    let records = [
        record("widgets", &[(WIDGETS, "main")], WIDGETS),
        record("gadgets", &[(GADGETS, "main")], "acme/gadget-issues"),
    ];
    let senders = ProjectSenders::new(
        Senders::new(&Trust::default(), vec![login("mintswarm-dev-keeper[bot]")]),
        ProjectRoutes::new(&records).expect("no repository is shared"),
    )
    .with_permissions(source.shared(), &records);
    let trust = Trust {
        labels: vec!["mintswarm".to_owned()],
        authors: authors.iter().map(|name| login(name)).collect(),
        own: Vec::new(),
    };
    for project in ["widgets", "gadgets"] {
        senders.set(&ProjectId(project.to_owned()), &trust, permission);
    }
    senders
}

/// An `issue_comment` delivery on `repository` sent by `sender`, a bot when `bot`, whose
/// comment `author` wrote.
fn comment(repository: &str, sender: &str, bot: bool, author: &str) -> Vec<u8> {
    let kind = if bot { "Bot" } else { "User" };
    serde_json::to_vec(&json!({
        "action": "created",
        "repository": { "full_name": repository },
        "issue": { "number": 7, "title": "A title" },
        "comment": { "body": "Hello", "user": { "login": author, "type": "User" } },
        "sender": { "login": sender, "type": kind },
    }))
    .expect("a JSON body")
}

/// The classes of the sender and the body author of `body`, classed by `senders` with the
/// lookups made before `deadline`.
async fn classes(
    senders: &ProjectSenders,
    body: Vec<u8>,
    deadline: Option<Instant>,
) -> (ActorClass, Option<ActorClass>) {
    let looked = senders
        .look_up("issue_comment", &body, deadline, None)
        .await;
    let normalised = normalise("d1", "issue_comment", body, &looked).expect("a delivery");
    let sender = normalised.event.actor.expect("a sender").class();
    let Some(watch_event::Body::GithubWebhook(webhook)) = normalised.event.body else {
        panic!("a webhook body");
    };
    (sender, webhook.body_author.map(|author| author.class()))
}

async fn sender_class(senders: &ProjectSenders, sender: &str, bot: bool) -> ActorClass {
    classes(senders, comment(WIDGETS, sender, bot, "someone"), None)
        .await
        .0
}

#[tokio::test]
async fn permission_write_classes_a_writer_maintainer_and_a_reader_person_or_app() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .with("reader", Some(RepoRole::Read))
        .with("reader[bot]", Some(RepoRole::Read));
    let senders = table(&source, &[], TrustPermission::Write);
    assert_eq!(
        sender_class(&senders, "writer", false).await,
        ActorClass::Maintainer
    );
    assert_eq!(
        sender_class(&senders, "reader", false).await,
        ActorClass::Person
    );
    assert_eq!(
        sender_class(&senders, "reader[bot]", true).await,
        ActorClass::App
    );
}

#[tokio::test]
async fn the_body_author_is_classed_by_permission_too() {
    let source = FakePermissions::new().with("writer", Some(RepoRole::Admin));
    let senders = table(&source, &[], TrustPermission::Maintain);
    let (sender, author) =
        classes(&senders, comment(WIDGETS, "other", false, "Writer"), None).await;
    assert_eq!(sender, ActorClass::Person);
    assert_eq!(author, Some(ActorClass::Maintainer));
}

#[tokio::test]
async fn a_listed_author_list_decides_alone_even_for_an_admin() {
    let source = FakePermissions::new().with("boss", Some(RepoRole::Admin));
    let senders = table(&source, &["alice"], TrustPermission::Write);
    assert_eq!(
        sender_class(&senders, "boss", false).await,
        ActorClass::Person
    );
    assert_eq!(
        sender_class(&senders, "Alice", false).await,
        ActorClass::Maintainer
    );
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn permission_none_classes_no_one_maintainer_and_looks_nothing_up() {
    let source = FakePermissions::new().with("boss", Some(RepoRole::Admin));
    let senders = table(&source, &[], TrustPermission::Off);
    assert_eq!(
        sender_class(&senders, "boss", false).await,
        ActorClass::Person
    );
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn a_failed_lookup_is_not_maintainer() {
    let source = FakePermissions::new().with("writer", None);
    let senders = table(&source, &[], TrustPermission::Write);
    assert_eq!(
        sender_class(&senders, "writer", false).await,
        ActorClass::Person
    );
    assert_eq!(
        sender_class(&senders, "writer[bot]", true).await,
        ActorClass::App
    );
}

#[tokio::test]
async fn a_lookup_past_the_deadline_is_not_maintainer() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .delayed(Duration::from_secs(60));
    let senders = table(&source, &[], TrustPermission::Write);
    let deadline = Instant::now() + Duration::from_millis(50);
    let (sender, _) = classes(
        &senders,
        comment(WIDGETS, "writer", false, "someone"),
        Some(deadline),
    )
    .await;
    assert_eq!(sender, ActorClass::Person);
}

#[tokio::test(start_paused = true)]
async fn a_lookup_past_its_budget_is_unknown_while_the_queue_is_open() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .with("author", Some(RepoRole::Write))
        .delayed(Duration::from_secs(60));
    let senders = table(&source, &[], TrustPermission::Write);
    let started = Instant::now();
    let (sender, author) =
        classes(&senders, comment(WIDGETS, "writer", false, "author"), None).await;
    assert_eq!(sender, ActorClass::Person);
    assert_eq!(author, Some(ActorClass::Person));
    assert_eq!(started.elapsed(), LOOKUP_BUDGET);
}

#[tokio::test(start_paused = true)]
async fn a_lookup_within_its_budget_is_read() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .delayed(LOOKUP_BUDGET / 4);
    let senders = table(&source, &[], TrustPermission::Write);
    let (sender, _) = classes(&senders, comment(WIDGETS, "writer", false, "someone"), None).await;
    assert_eq!(sender, ActorClass::Maintainer);
}

#[tokio::test(start_paused = true)]
async fn a_lookup_in_flight_when_a_stop_begins_ends_the_append_allowance_before_its_deadline() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .delayed(Duration::from_secs(60));
    let senders = table(&source, &[], TrustPermission::Write);
    let (mark, stop) = watch::channel(None);
    let started = Instant::now();
    let deadline = started + Duration::from_secs(3);
    let stopping = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        mark.send_replace(Some(deadline));
    };
    let body = comment(WIDGETS, "writer", false, "someone");
    let (looked, ()) = tokio::join!(
        senders.look_up("issue_comment", &body, None, Some(&stop)),
        stopping
    );
    assert_eq!(started.elapsed(), Duration::from_secs(3) - APPEND_ALLOWANCE);
    let normalised = normalise("d1", "issue_comment", body, &looked).expect("a delivery");
    assert_eq!(
        normalised.event.actor.expect("a sender").class(),
        ActorClass::Person
    );
}

#[tokio::test]
async fn own_logins_stay_self_and_are_never_looked_up() {
    let source = FakePermissions::new().with("mintswarm-dev-keeper[bot]", Some(RepoRole::Admin));
    let senders = table(&source, &[], TrustPermission::Write);
    let keeper = "mintswarm-dev-keeper[bot]";
    let (sender, author) = classes(&senders, comment(WIDGETS, keeper, true, keeper), None).await;
    assert_eq!(sender, ActorClass::Self_);
    assert_eq!(author, Some(ActorClass::Self_));
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn a_repository_that_is_no_tracking_tracker_looks_nothing_up() {
    let source = FakePermissions::new().with("writer", Some(RepoRole::Admin));
    let senders = table(&source, &[], TrustPermission::Write);
    let (sender, _) = classes(&senders, comment(GADGETS, "writer", false, "someone"), None).await;
    assert_eq!(sender, ActorClass::Person);
    assert_eq!(source.calls(), 0);
    assert!(senders.roles(GADGETS).is_none());
    assert!(senders.roles("ACME/Widgets").is_some());
}

#[tokio::test]
async fn a_table_without_a_source_looks_nothing_up() {
    let senders = ProjectSenders::default();
    let looked = senders
        .look_up(
            "issue_comment",
            &comment(WIDGETS, "writer", false, "x"),
            None,
            None,
        )
        .await;
    let normalised = normalise(
        "d1",
        "issue_comment",
        comment(WIDGETS, "writer", false, "x"),
        &looked,
    )
    .expect("a delivery");
    assert_eq!(
        normalised.event.actor.expect("a sender").class(),
        ActorClass::Person
    );
}
