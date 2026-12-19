//! The approvals and PR triggers: design #548 §5's table of deliveries, the `SELF` filter and
//! its package and dismissal exceptions, the label filters, the recorded deliveries through the normaliser,
//! the sender a `plan approved` label carries, and the merge with a state-sync cause.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::HashMap;
use std::path::PathBuf;

use mintswarm_config::load_repo_config;
use mintswarm_core::approvals::trigger::{ApprovalCause, Sender, reduce};
use mintswarm_core::item_dag::trigger::{Target, reduce as state_sync_reduce};
use mintswarm_core::keeper::checks::HOLD_LABEL;
use mintswarm_core::state_sync::queue::Entry;
use mintswarm_core::watch::{Normalised, Senders, WEBHOOK_KIND, normalise, untrusted};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::{
    Actor, ActorClass, ActorType, GitHubWebhook, ItemKind, Subject, WatchEvent, watch_event,
};
use mintswarm_rules::command::PackageKind;
use serde_json::{Value, json};

const REPO: &str = "mintswarm/mintswarm";
const OTHER: &str = "someone/else";
const LABEL: &str = "msw-state:plan approved";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// The time every built delivery is received at, in whole seconds.
const AT_SECONDS: i64 = 1_795_514_700;
/// [`AT_SECONDS`] in RFC 3339.
const AT: &str = "2026-11-24T10:05:00Z";

/// When every built and normalised event was received.
fn at() -> Timestamp {
    Timestamp {
        seconds: AT_SECONDS,
        nanos: 0,
    }
}

/// One delivery, built in the test.
struct Delivery {
    event: &'static str,
    action: &'static str,
    kind: ItemKind,
    number: u64,
    repository: &'static str,
    class: ActorClass,
    body: Option<String>,
    detail: Vec<(&'static str, String)>,
}

fn delivery(event: &'static str, action: &'static str, kind: ItemKind, number: u64) -> Delivery {
    Delivery {
        event,
        action,
        kind,
        number,
        repository: REPO,
        class: ActorClass::Person,
        body: None,
        detail: Vec::new(),
    }
}

impl Delivery {
    fn by(mut self, class: ActorClass) -> Self {
        self.class = class;
        self
    }

    fn body(mut self, body: &str) -> Self {
        self.body = Some(body.to_owned());
        self
    }

    fn detail(mut self, key: &'static str, value: &str) -> Self {
        self.detail.push((key, value.to_owned()));
        self
    }

    fn in_repository(mut self, repository: &'static str) -> Self {
        self.repository = repository;
        self
    }

    fn event(&self) -> WatchEvent {
        WatchEvent {
            kind: WEBHOOK_KIND.to_owned(),
            subject: Some(Subject {
                repository: self.repository.to_owned(),
                item_kind: self.kind.into(),
                number: self.number,
                ..Subject::default()
            }),
            actor: Some(Actor {
                login: "someone".to_owned(),
                r#type: if self.class == ActorClass::Self_ {
                    ActorType::Plane
                } else {
                    ActorType::User
                }
                .into(),
                class: self.class.into(),
                ..Actor::default()
            }),
            at: Some(at()),
            body: Some(watch_event::Body::GithubWebhook(GitHubWebhook {
                event: self.event.to_owned(),
                action: self.action.to_owned(),
                body: self.body.as_deref().map(untrusted),
                detail: self
                    .detail
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), untrusted(value)))
                    .collect::<HashMap<_, _>>(),
                ..GitHubWebhook::default()
            })),
            ..WatchEvent::default()
        }
    }

    fn reduce(&self) -> Vec<(IssueNumber, Entry)> {
        reduce(&self.event(), REPO, Some(LABEL))
    }
}

fn issue(number: u64, cause: ApprovalCause) -> Vec<(IssueNumber, Entry)> {
    vec![(IssueNumber(number), Entry::approvals(cause))]
}

/// The entry of a `labeled` delivery on `number` by `login` at [`AT`].
fn labeled(number: u64, login: &str, is_bot: bool) -> Vec<(IssueNumber, Entry)> {
    vec![(
        IssueNumber(number),
        Entry::labeled(Sender {
            login: Login(login.to_owned()),
            is_bot,
            at: AT.to_owned(),
        }),
    )]
}

fn pull(number: u64) -> Vec<(IssueNumber, Entry)> {
    vec![(IssueNumber(number), Entry::pull())]
}

fn package(kind: PackageKind) -> String {
    format!(
        "{}\n{}\nPlease approve.",
        kind.marker(),
        kind.digest_line(SHA)
    )
}

const TRIGGERED: ApprovalCause = ApprovalCause::Triggered;

#[test]
fn every_row_of_the_table_queues_its_issue_or_pull_request() {
    let cases: Vec<(Delivery, Vec<(IssueNumber, Entry)>)> = vec![
        (
            delivery("issue_comment", "created", ItemKind::Issue, 7).body("Approve"),
            issue(7, TRIGGERED),
        ),
        (
            delivery("issue_comment", "edited", ItemKind::Issue, 7).body("Approve"),
            issue(7, TRIGGERED),
        ),
        (
            delivery("issue_comment", "deleted", ItemKind::Issue, 7),
            vec![],
        ),
        (
            delivery("issue_comment", "created", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("issue_comment", "edited", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("issues", "closed", ItemKind::Issue, 7),
            issue(7, TRIGGERED),
        ),
        (
            delivery("issues", "reopened", ItemKind::Issue, 7),
            issue(7, TRIGGERED),
        ),
        (delivery("issues", "opened", ItemKind::Issue, 7), vec![]),
        (
            delivery("issues", "labeled", ItemKind::Issue, 7).detail("label", LABEL),
            labeled(7, "someone", false),
        ),
        (
            delivery("issues", "unlabeled", ItemKind::Issue, 7)
                .detail("label", "MSW-State:Plan Approved"),
            issue(7, TRIGGERED),
        ),
        (
            delivery("pull_request_review", "submitted", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("pull_request_review", "dismissed", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("pull_request_review", "edited", ItemKind::PullRequest, 8),
            vec![],
        ),
        (
            delivery(
                "pull_request_review_comment",
                "created",
                ItemKind::PullRequest,
                8,
            ),
            pull(8),
        ),
        (
            delivery(
                "pull_request_review_comment",
                "deleted",
                ItemKind::PullRequest,
                8,
            ),
            pull(8),
        ),
        (
            delivery(
                "pull_request_review_thread",
                "resolved",
                ItemKind::PullRequest,
                8,
            ),
            pull(8),
        ),
        (
            delivery(
                "pull_request_review_thread",
                "unresolved",
                ItemKind::PullRequest,
                8,
            ),
            pull(8),
        ),
        (
            delivery("pull_request", "synchronize", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("pull_request", "ready_for_review", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("pull_request", "labeled", ItemKind::PullRequest, 8)
                .detail("label", HOLD_LABEL),
            pull(8),
        ),
        (
            delivery("pull_request", "unlabeled", ItemKind::PullRequest, 8).detail("label", "Hold"),
            pull(8),
        ),
        (
            delivery("pull_request", "opened", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("pull_request", "opened", ItemKind::PullRequest, 8).by(ActorClass::Self_),
            pull(8),
        ),
        (
            delivery("pull_request", "reopened", ItemKind::PullRequest, 8),
            pull(8),
        ),
        (
            delivery("pull_request", "edited", ItemKind::PullRequest, 8)
                .detail("base_changed", "true"),
            pull(8),
        ),
        (
            delivery("pull_request", "edited", ItemKind::PullRequest, 8),
            vec![],
        ),
        (
            delivery("pull_request", "closed", ItemKind::PullRequest, 8),
            vec![],
        ),
        (
            delivery("check_suite", "completed", ItemKind::None, 0).detail("pull_requests", "8,9"),
            [pull(8), pull(9)].concat(),
        ),
        (
            delivery("check_suite", "completed", ItemKind::None, 0),
            vec![],
        ),
        (
            delivery("check_suite", "requested", ItemKind::None, 0).detail("pull_requests", "8"),
            vec![],
        ),
        (delivery("push", "", ItemKind::None, 0), vec![]),
    ];
    for (delivery, expected) in cases {
        assert_eq!(
            delivery.reduce(),
            expected,
            "{} {}",
            delivery.event,
            delivery.action
        );
    }
}

#[test]
fn only_the_planes_repository_and_real_numbers_count() {
    let other = delivery("issue_comment", "created", ItemKind::Issue, 7).in_repository(OTHER);
    assert!(other.reduce().is_empty());
    let cased = delivery("issue_comment", "created", ItemKind::Issue, 7)
        .in_repository("MintSwarm/MintSwarm");
    assert_eq!(cased.reduce(), issue(7, TRIGGERED));
    assert!(
        delivery("issue_comment", "created", ItemKind::Issue, 0)
            .reduce()
            .is_empty()
    );
    let suite = delivery("check_suite", "completed", ItemKind::None, 0)
        .detail("pull_requests", "0,8")
        .in_repository(OTHER);
    assert!(suite.reduce().is_empty());
    let zero = delivery("check_suite", "completed", ItemKind::None, 0).detail("pull_requests", "0");
    assert!(zero.reduce().is_empty());
    let mut wrong_kind = delivery("issues", "closed", ItemKind::Issue, 7).event();
    wrong_kind.kind = "other.kind".to_owned();
    assert!(reduce(&wrong_kind, REPO, Some(LABEL)).is_empty());
}

#[test]
fn self_comments_and_reviews_queue_nothing() {
    for own in [
        delivery("issue_comment", "created", ItemKind::Issue, 7).body("Approve"),
        delivery("issue_comment", "edited", ItemKind::Issue, 7).body("Approve"),
        delivery("issue_comment", "created", ItemKind::PullRequest, 8),
        delivery("pull_request_review", "submitted", ItemKind::PullRequest, 8),
        delivery(
            "pull_request_review_comment",
            "created",
            ItemKind::PullRequest,
            8,
        ),
    ] {
        let own = own.by(ActorClass::Self_);
        assert!(own.reduce().is_empty(), "{} {}", own.event, own.action);
    }
}

#[test]
fn a_new_package_from_self_opens_its_issue() {
    for kind in PackageKind::ALL {
        let created = delivery("issue_comment", "created", ItemKind::Issue, 7)
            .by(ActorClass::Self_)
            .body(&package(kind));
        assert_eq!(
            created.reduce(),
            issue(7, ApprovalCause::Opened),
            "{kind:?}"
        );

        // A package without a well-formed digest line is still a package.
        let not_current = delivery("issue_comment", "created", ItemKind::Issue, 7)
            .by(ActorClass::Self_)
            .body(kind.marker());
        assert_eq!(not_current.reduce(), issue(7, ApprovalCause::Opened));

        let edited = delivery("issue_comment", "edited", ItemKind::Issue, 7)
            .by(ActorClass::Self_)
            .body(&package(kind));
        assert!(edited.reduce().is_empty(), "{kind:?}");

        let on_a_pull = delivery("issue_comment", "created", ItemKind::PullRequest, 8)
            .by(ActorClass::Self_)
            .body(&package(kind));
        assert!(on_a_pull.reduce().is_empty(), "{kind:?}");
    }
}

#[test]
fn a_relayed_steer_from_self_queues_nothing() {
    let steer = format!(
        "<!-- mintswarm: steer -->\n<!-- mintswarm: approval steer -->\nApprove\n{}",
        PackageKind::Plan.digest_line(SHA)
    );
    let own = delivery("issue_comment", "created", ItemKind::Issue, 7)
        .by(ActorClass::Self_)
        .body(&steer);
    assert!(own.reduce().is_empty());
}

#[test]
fn self_label_and_suite_deliveries_still_queue() {
    let label = delivery("issues", "labeled", ItemKind::Issue, 7)
        .detail("label", LABEL)
        .by(ActorClass::Self_);
    assert_eq!(label.reduce(), labeled(7, "someone", true));
    let suite = delivery("check_suite", "completed", ItemKind::None, 0)
        .detail("pull_requests", "8")
        .by(ActorClass::Self_);
    assert_eq!(suite.reduce(), pull(8));
}

#[test]
fn a_thread_delivery_queues_its_pull_request_whoever_sent_it() {
    // The bee resolves most threads, so no `SELF` filter. No reopened thread was ever recorded,
    // so its action's name is not relied on: any action of the event counts.
    for action in ["resolved", "unresolved", "another"] {
        for class in [ActorClass::Self_, ActorClass::Person] {
            let thread = delivery(
                "pull_request_review_thread",
                action,
                ItemKind::PullRequest,
                8,
            )
            .by(class);
            assert_eq!(thread.reduce(), pull(8), "{action} {class:?}");
        }
    }
    let elsewhere = delivery(
        "pull_request_review_thread",
        "resolved",
        ItemKind::PullRequest,
        8,
    )
    .in_repository(OTHER);
    assert!(elsewhere.reduce().is_empty());
}

#[test]
fn only_the_hold_and_plan_approved_labels_count() {
    let other = delivery("issues", "labeled", ItemKind::Issue, 7).detail("label", "bug");
    assert!(other.reduce().is_empty());
    let unnamed = delivery("issues", "labeled", ItemKind::Issue, 7);
    assert!(unnamed.reduce().is_empty());
    // In field mode no label is a value.
    let field_mode = delivery("issues", "labeled", ItemKind::Issue, 7).detail("label", LABEL);
    assert!(reduce(&field_mode.event(), REPO, None).is_empty());
    let pull_label = delivery("pull_request", "labeled", ItemKind::PullRequest, 8)
        .detail("label", "needs-review");
    assert!(pull_label.reduce().is_empty());
}

/// The smallest config the loader accepts that trusts `maintainer`.
const CONFIG: &str = "tracker:
  ingest:
    trusted:
      authors: [maintainer]
components:
  core:
    paths: [\"x/**\"]
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).unwrap()
}

/// `payload` as delivery `event`, normalised with `mintswarm-dev-keeper[bot]` as the plane and
/// `mintswarm-dev-bee[bot]` as its runner.
fn normalised(event: &str, payload: &Value) -> WatchEvent {
    let config = load_repo_config(CONFIG).unwrap();
    let senders = Senders::new(
        config.trust(),
        vec![
            Login("mintswarm-dev-keeper[bot]".to_owned()),
            Login("mintswarm-dev-bee[bot]".to_owned()),
        ],
    );
    let body = serde_json::to_vec(payload).unwrap();
    let mut event = normalise(
        "00000000-0000-4000-8000-000000000001",
        event,
        body,
        &senders,
    )
    .unwrap()
    .event;
    event.at = Some(at());
    event
}

#[test]
fn recorded_deliveries_queue_through_the_normaliser() {
    let comment = fixture("issue_comment.created");
    assert_eq!(
        reduce(&normalised("issue_comment", &comment), REPO, Some(LABEL)),
        issue(547, TRIGGERED)
    );

    let approved = fixture("pull_request_review.submitted.approved");
    assert_eq!(
        reduce(
            &normalised("pull_request_review", &approved),
            REPO,
            Some(LABEL)
        ),
        pull(551)
    );

    // The plane's own review queues nothing.
    let commented = fixture("pull_request_review.submitted.commented");
    assert!(
        reduce(
            &normalised("pull_request_review", &commented),
            REPO,
            Some(LABEL)
        )
        .is_empty()
    );

    // The bee's push dismissed a person's approval, so the bee sends the dismissal, and it still
    // queues its pull request.
    let dismissed = normalised(
        "pull_request_review",
        &fixture("pull_request_review.dismissed"),
    );
    assert_eq!(
        dismissed.actor.as_ref().map(Actor::class),
        Some(ActorClass::Self_)
    );
    assert_eq!(reduce(&dismissed, REPO, Some(LABEL)), pull(2008));

    // The suite is sent by the runner's App, and still queues its pull request.
    let suite = fixture("check_suite.completed");
    assert_eq!(
        reduce(&normalised("check_suite", &suite), REPO, Some(LABEL)),
        pull(524)
    );

    let mut labeled = fixture("issues.labeled");
    assert!(reduce(&normalised("issues", &labeled), REPO, Some(LABEL)).is_empty());
    labeled["label"]["name"] = json!(LABEL);
    assert_eq!(
        reduce(&normalised("issues", &labeled), REPO, Some(LABEL)),
        self::labeled(598, "maintainer", false)
    );

    // A package the plane posts opens its issue.
    let mut package_comment = fixture("issue_comment.created");
    package_comment["sender"]["login"] = json!("mintswarm-dev-keeper[bot]");
    package_comment["sender"]["type"] = json!("Bot");
    package_comment["comment"]["body"] = json!(package(PackageKind::Design));
    assert_eq!(
        reduce(
            &normalised("issue_comment", &package_comment),
            REPO,
            Some(LABEL)
        ),
        issue(547, ApprovalCause::Opened)
    );
}

#[test]
fn a_label_carries_its_sender_only_when_it_can_be_read() {
    let label = || delivery("issues", "labeled", ItemKind::Issue, 7).detail("label", LABEL);

    // No time, no sender.
    let mut untimed = label().event();
    untimed.at = None;
    assert_eq!(reduce(&untimed, REPO, Some(LABEL)), issue(7, TRIGGERED));

    // No actor or an empty login, no sender.
    let mut anonymous = label().event();
    anonymous.actor = None;
    assert_eq!(reduce(&anonymous, REPO, Some(LABEL)), issue(7, TRIGGERED));
    let mut unnamed = label().event();
    if let Some(actor) = unnamed.actor.as_mut() {
        actor.login.clear();
    }
    assert_eq!(reduce(&unnamed, REPO, Some(LABEL)), issue(7, TRIGGERED));

    // A bot's label is a bot's, and the nanoseconds are dropped.
    let mut by_bot = label().event();
    if let Some(actor) = by_bot.actor.as_mut() {
        actor.r#type = ActorType::Bot.into();
    }
    by_bot.at = Some(Timestamp {
        seconds: AT_SECONDS,
        nanos: 500_000_000,
    });
    assert_eq!(
        reduce(&by_bot, REPO, Some(LABEL)),
        labeled(7, "someone", true)
    );

    // A removed label carries no sender.
    let removed = delivery("issues", "unlabeled", ItemKind::Issue, 7).detail("label", LABEL);
    assert_eq!(removed.reduce(), issue(7, TRIGGERED));
}

#[test]
fn a_merge_keeps_the_later_label_sender() {
    let sender = |login: &str| Sender {
        login: Login(login.to_owned()),
        is_bot: false,
        at: AT.to_owned(),
    };
    let mut first = Entry::labeled(sender("first"));
    first.merge(Entry::labeled(sender("second")));
    assert_eq!(first.label, Some(sender("second")));
    first.merge(Entry::approvals(TRIGGERED));
    assert_eq!(first.label, Some(sender("second")));

    // A package delivery merged in keeps the sender and makes the cause `Opened`.
    let mut label = Entry::labeled(sender("owner"));
    label.merge(Entry::approvals(ApprovalCause::Opened));
    assert_eq!(label.label, Some(sender("owner")));
    assert_eq!(label.approvals, Some(ApprovalCause::Opened));
    let mut opened = Entry::approvals(ApprovalCause::Opened);
    opened.merge(Entry::labeled(sender("owner")));
    assert_eq!(opened.label, Some(sender("owner")));
    assert_eq!(opened.approvals, Some(ApprovalCause::Opened));
}

#[test]
fn a_closed_issue_merges_both_causes_into_one_entry() {
    let event = delivery("issues", "closed", ItemKind::Issue, 7).event();
    let wrapped = Normalised {
        event: event.clone(),
        payload: b"{}".to_vec(),
    };
    let mut entries: Vec<(IssueNumber, Entry)> = state_sync_reduce(&wrapped, REPO, None)
        .into_iter()
        .filter_map(|target: Target| Some((target.item.issue().clone(), target.entry?)))
        .collect();
    entries.extend(reduce(&event, REPO, Some(LABEL)));
    assert_eq!(entries.len(), 2);
    let mut merged = entries[0].1.clone();
    merged.merge(entries[1].1.clone());
    assert_eq!(merged.cause, Entry::triggered(Vec::new()).cause);
    assert_eq!(merged.approvals, Some(TRIGGERED));
    assert!(merged.fan_out);
    assert!(!merged.pull);

    // Opened outlasts a later trigger, and a PR cause survives a merge.
    let mut opened = Entry::approvals(ApprovalCause::Opened);
    opened.merge(Entry::approvals(TRIGGERED));
    assert_eq!(opened.approvals, Some(ApprovalCause::Opened));
    let mut triggered = Entry::approvals(TRIGGERED);
    triggered.merge(Entry::approvals(ApprovalCause::Opened));
    assert_eq!(triggered.approvals, Some(ApprovalCause::Opened));
    let mut pull = Entry::pull();
    pull.merge(Entry::approvals(TRIGGERED));
    assert!(pull.pull);
    assert_eq!(pull.cause, None);
}
