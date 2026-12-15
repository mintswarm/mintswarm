//! From a normalised delivery to the numbers it names, design §5.1 of #831 and §8 of #578.
//!
//! The reduction is pure: it reads only the event and its raw payload, never the tracker.
//! [`reduce`] gives one [`Target`] per number: the number whose `reconcile` job re-reads it into
//! the work-item DAG, with, where state-sync acts on the delivery, the [`Entry`] of its
//! `evaluate` job.
//!
//! - **Reconcile targets.** An `issues` delivery of an issue in the plane's own repository names
//!   that issue, an assignment or field write included, whoever sent it; an `issue_dependencies`
//!   or `sub_issues` delivery that touches the repository names both its sides, each in its own
//!   repository.
//! - **State-sync's entries.** A close or reopen of an issue gives that issue, marked for
//!   fan-out, so its evaluation reads the issues it blocks. A dependency change gives the blocked
//!   issue, with the blocker, its repository and the change as its cause, so a blocker in
//!   another repository is named as one too. Only blocked issues in the plane's own repository
//!   get one. A sub-issue change gives the parent, when it is in the plane's own repository,
//!   the children mark, so its evaluation reads a decomposed parent's children even when the
//!   parent is closed; the child keeps its reconcile alone.
//! - **The pick-up.** The write that sets an issue to `queued`, by anyone but the keeper, gives
//!   that issue an entry, merged into the target its delivery already names, which the rule then
//!   evaluates with no step of the session's own; it reads the raw payload for a field's name and
//!   option, which the normalised event does not carry.
//!
//! [`reduce_pull`] gives the pull request a `pull_request` or `pull_request_review` delivery
//! names in one of the project's code repositories, whose `reconcile_pull` job re-reads it into
//! the DAG's pull rows; it never carries an entry.

use std::time::Duration;

use mintswarm_config::QUEUED;
use mintswarm_domain::field::{FieldSource, LabelPattern};
use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::item_dag::{ItemKey, reconcile_key, reconcile_payload};
use mintswarm_domain::item_graph::ItemRef;
use mintswarm_domain::tracker::Login;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{NewJob, NewJobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::watch::v1;
use serde_json::{Map, Value};

use crate::state_sync::queue::Entry;
use crate::state_sync::rule::{BlockerChange, BlockerChangeKind};
use crate::watch::{Normalised, WEBHOOK_KIND};

/// The `issues` actions whose issue is reconciled.
const ISSUE_ACTIONS: [&str; 14] = [
    "opened",
    "edited",
    "labeled",
    "unlabeled",
    "typed",
    "untyped",
    "assigned",
    "unassigned",
    "field_added",
    "field_removed",
    "closed",
    "reopened",
    "deleted",
    "transferred",
];

/// The `issue_dependencies` actions.
const DEPENDENCY_ACTIONS: [&str; 4] = [
    "blocked_by_added",
    "blocked_by_removed",
    "blocking_added",
    "blocking_removed",
];

/// The `sub_issues` actions.
const SUB_ISSUE_ACTIONS: [&str; 4] = [
    "sub_issue_added",
    "sub_issue_removed",
    "parent_issue_added",
    "parent_issue_removed",
];

/// The `pull_request` actions whose pull request is reconciled.
const PULL_REQUEST_ACTIONS: [&str; 9] = [
    "opened",
    "edited",
    "synchronize",
    "ready_for_review",
    "converted_to_draft",
    "review_requested",
    "review_request_removed",
    "closed",
    "reopened",
];

/// The `pull_request_review` actions whose pull request is reconciled.
const PULL_REQUEST_REVIEW_ACTIONS: [&str; 2] = ["submitted", "dismissed"];

/// One number a delivery names: its `reconcile`, and the `evaluate` entry state-sync gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The number, its repository in ASCII lower case.
    pub item: ItemRef,
    /// The number's `evaluate` entry; `None` when state-sync does not act on the delivery.
    pub entry: Option<Entry>,
}

/// What the pick-up reads: `tracker.state`'s source and the keeper's login, whose own writes to
/// `queued` give no entry.
#[derive(Clone, Copy, Debug)]
pub struct PickUp<'a> {
    /// `tracker.state`'s source.
    pub source: &'a FieldSource,
    /// The keeper's login.
    pub keeper: &'a Login,
}

/// The targets `delivery` gives in `repository` (`owner/name`, compared ASCII
/// case-insensitively), merged per number in the order each first came, with
/// [`Entry::merge`]; empty for any delivery that is not a GitHub webhook or names no number.
///
/// - An `issues` delivery with `opened`, `edited`, `labeled`, `unlabeled`, `typed`, `untyped`,
///   `assigned`, `unassigned`, `field_added`, `field_removed`, `closed`, `reopened`, `deleted`
///   or `transferred` on an issue in `repository` gives the issue, whoever sent it.
/// - An `issue_dependencies` delivery with `blocked_by_added`, `blocked_by_removed`,
///   `blocking_added` or `blocking_removed` gives both sides, each in its own repository, or in
///   `repository` when the side names none.
/// - A `sub_issues` delivery with `sub_issue_added`, `sub_issue_removed`, `parent_issue_added`
///   or `parent_issue_removed` gives the raw payload's `parent_issue.number` and
///   `sub_issue.number`, each in its `parent_issue_repo.full_name` or `sub_issue_repo.full_name`,
///   else in the delivery's repository.
///
/// The sides of an `issue_dependencies` or `sub_issues` delivery are given only when at least
/// one of them is in `repository`. Number 0 is never given.
///
/// State-sync's entries are merged into their numbers' targets in `repository`: a close or
/// reopen of the issue, marked for fan-out, with a triggered cause that carries no blocker
/// change; a dependency change on a blocked issue in `repository`, with the blocking issue added
/// or removed as its cause, named with its own repository; a `sub_issues` delivery on its
/// parent side in `repository`, with [`Entry::children`], while the child side gets no entry;
/// and, with `pick_up` given, the
/// write that sets an issue to `queued`, whose `field_added` or `labeled` already names the
/// issue's target.
pub fn reduce(delivery: &Normalised, repository: &str, pick_up: Option<PickUp<'_>>) -> Vec<Target> {
    let event = &delivery.event;
    if event.kind != WEBHOOK_KIND {
        return Vec::new();
    }
    let Some(v1::watch_event::Body::GithubWebhook(webhook)) = &event.body else {
        return Vec::new();
    };
    let mut targets = Targets::default();
    let action = webhook.action.as_str();
    match webhook.event.as_str() {
        "issues" if ISSUE_ACTIONS.contains(&action) => {
            if let Some(subject) = issue_subject(event, repository) {
                targets.reconcile(ItemRef::new(repository, subject));
            }
        }
        "issue_dependencies" if DEPENDENCY_ACTIONS.contains(&action) => {
            if let Some(dependency) = &webhook.dependency {
                let side = |side: &Option<v1::ItemRef>| {
                    side.as_ref().map(|side| {
                        let named = if side.repository.is_empty() {
                            repository
                        } else {
                            &side.repository
                        };
                        (named.to_owned(), side.number)
                    })
                };
                targets.sides(
                    repository,
                    [side(&dependency.blocked), side(&dependency.blocking)],
                );
            }
        }
        "sub_issues" if SUB_ISSUE_ACTIONS.contains(&action) => {
            let given = event
                .subject
                .as_ref()
                .map_or("", |subject| subject.repository.as_str());
            let [parent, child] = sub_issue_sides(&delivery.payload, given);
            let parent_here = parent
                .as_ref()
                .filter(|(named, number)| *number != 0 && named.eq_ignore_ascii_case(repository))
                .map(|(_, number)| IssueNumber(*number));
            targets.sides(repository, [parent, child]);
            if let Some(parent) = parent_here {
                targets.merge(ItemRef::new(repository, parent), Entry::children());
            }
        }
        _ => {}
    }
    for (issue, entry) in entries(event, repository) {
        targets.merge(ItemRef::new(repository, issue), entry);
    }
    if let Some(given) = pick_up {
        for (issue, entry) in self::pick_up(delivery, repository, given.source, given.keeper) {
            targets.merge(ItemRef::new(repository, issue), entry);
        }
    }
    targets.0
}

/// The pull request `delivery` names, `(repository, number)` with the repository as the delivery
/// spells it, when it is in one of `code_repositories` (each `owner/name`, compared ASCII
/// case-insensitively); `None` for any delivery that is not a GitHub webhook or names no such
/// pull request.
///
/// - A `pull_request` delivery with `opened`, `edited`, `synchronize`, `ready_for_review`,
///   `converted_to_draft`, `review_requested`, `review_request_removed`, `closed` or `reopened`
///   gives its pull request.
/// - A `pull_request_review` delivery with `submitted` or `dismissed` gives the pull request
///   reviewed.
///
/// Number 0 is never given.
pub fn reduce_pull(
    delivery: &Normalised,
    code_repositories: &[String],
) -> Option<(String, PrNumber)> {
    let event = &delivery.event;
    if event.kind != WEBHOOK_KIND {
        return None;
    }
    let Some(v1::watch_event::Body::GithubWebhook(webhook)) = &event.body else {
        return None;
    };
    let action = webhook.action.as_str();
    let listed = match webhook.event.as_str() {
        "pull_request" => PULL_REQUEST_ACTIONS.contains(&action),
        "pull_request_review" => PULL_REQUEST_REVIEW_ACTIONS.contains(&action),
        _ => false,
    };
    let subject = event.subject.as_ref()?;
    let code = code_repositories
        .iter()
        .any(|code| code.eq_ignore_ascii_case(&subject.repository));
    (listed && code && subject.item_kind() == v1::ItemKind::PullRequest && subject.number != 0)
        .then(|| (subject.repository.clone(), PrNumber(subject.number)))
}

/// The `reconcile` job of `key` at `priority`: a plane service job of `key`'s project and
/// number, keyed by [`reconcile_key`], whose payload names the repository
/// ([`reconcile_payload`]), ready at once.
pub fn reconcile_job(key: &ItemKey, priority: i32) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: key.project().clone(),
            issue: Some(key.issue().clone()),
        }),
        kind: Kind::Job(JobKind::Reconcile),
        executor: Executor::Plane,
        requirements: Value::Object(Map::new()),
        payload: Value::Object(reconcile_payload(key)),
        priority,
        delay: Duration::ZERO,
        coalesce_key: Some(reconcile_key(key)),
    }
}

/// The targets of one delivery, in the order each first came.
#[derive(Default)]
struct Targets(Vec<Target>);

impl Targets {
    /// The target of `item`, added with no entry when absent.
    fn target(&mut self, item: ItemRef) -> &mut Target {
        let index = match self.0.iter().position(|target| target.item == item) {
            Some(index) => index,
            None => {
                self.0.push(Target { item, entry: None });
                self.0.len() - 1
            }
        };
        &mut self.0[index]
    }

    /// Adds `item`'s target when absent.
    fn reconcile(&mut self, item: ItemRef) {
        self.target(item);
    }

    /// Merges `entry` into `item`'s target, which is added when absent.
    fn merge(&mut self, item: ItemRef, entry: Entry) {
        let target = self.target(item);
        match &mut target.entry {
            Some(known) => known.merge(entry),
            None => target.entry = Some(entry),
        }
    }

    /// Adds the target of each side, `(repository, number)`, with a number, when at least one
    /// side is in `repository`.
    fn sides<const N: usize>(&mut self, repository: &str, sides: [Option<(String, u64)>; N]) {
        let sides: Vec<(String, u64)> = sides
            .into_iter()
            .flatten()
            .filter(|(_, number)| *number != 0)
            .collect();
        if !sides
            .iter()
            .any(|(named, _)| named.eq_ignore_ascii_case(repository))
        {
            return;
        }
        for (named, number) in sides {
            self.reconcile(ItemRef::new(named, IssueNumber(number)));
        }
    }
}

/// The number of `event`'s subject when it is an issue in `repository`, compared ASCII
/// case-insensitively, other than 0.
fn issue_subject(event: &v1::WatchEvent, repository: &str) -> Option<IssueNumber> {
    let subject = event.subject.as_ref()?;
    (subject.item_kind() == v1::ItemKind::Issue
        && subject.number != 0
        && subject.repository.eq_ignore_ascii_case(repository))
    .then_some(IssueNumber(subject.number))
}

/// The parent and the sub-issue of a `sub_issues` delivery's raw `payload`, each with its
/// repository, `given` when the payload names none.
fn sub_issue_sides(payload: &[u8], given: &str) -> [Option<(String, u64)>; 2] {
    let Ok(payload) = serde_json::from_slice::<Value>(payload) else {
        return [None, None];
    };
    let side = |issue: &str, repo: &str| {
        let number = payload.pointer(&format!("/{issue}/number"))?.as_u64()?;
        let named = payload
            .pointer(&format!("/{repo}/full_name"))
            .and_then(Value::as_str)
            .filter(|named| !named.is_empty())
            .unwrap_or(given);
        Some((named.to_owned(), number))
    };
    [
        side("parent_issue", "parent_issue_repo"),
        side("sub_issue", "sub_issue_repo"),
    ]
}

/// State-sync's entries `event` gives in `repository` (`owner/name`, compared ASCII
/// case-insensitively), each with its issue; empty for any event that concerns no issue there.
///
/// - An `issues` event with `closed` or `reopened` on an issue gives that issue, marked for
///   fan-out, with a triggered cause that carries no blocker change.
/// - An `issue_dependencies` event with `blocked_by_added`, `blocked_by_removed`,
///   `blocking_added` or `blocking_removed` gives the blocked issue, with the blocking issue
///   added or removed as its cause, named with its own repository, which is `repository` when
///   the payload gives none.
fn entries(event: &v1::WatchEvent, repository: &str) -> Vec<(IssueNumber, Entry)> {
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
fn pick_up(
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
