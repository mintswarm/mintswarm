//! The `github.webhook` normaliser and the sender classifier (design 5.3, 6.3, B4).
//!
//! [`normalise`] turns one verified GitHub delivery into a [`v1::WatchEvent`] whose body is a
//! complete [`v1::GitHubWebhook`], and hands the raw body back beside it for the store. Every
//! GitHub-written string travels as [`v1::UntrustedText`]; the summary is built only from
//! structured fields. An `issue_dependencies` delivery is about the issue in its `repository`,
//! and its [`v1::IssueDependency`] names the blocked and the blocking issue with their
//! repositories. A completed `check_suite` names its pull requests by number in the `detail`
//! key `pull_requests`, since it has no subject number.
//!
//! The account that opened a body's text travels beside it as `body_author`, classed as the
//! sender is, except for a transferred issue.
//!
//! Beside `event` and `action`, the attributes carry eight facts that [`normalise`] validates
//! against a closed set or a fixed form, each set only when its value passes: `conclusion`,
//! `head_sha`, `pull_requests`, `review_state`, `app`, `check_name`, `action_identifier` and
//! `comment_url`. A `check_run` click, a `requested_action` or `rerequested` delivery, carries
//! `app`, `check_name`, `head_sha` and `pull_requests`, and a `requested_action` also its
//! button's `action_identifier`; its `external_id` stays in `detail`. The rest of the
//! GitHub-written text stays in `detail` as untrusted text, the branch names `head_branch` and
//! `ref` included, which are only form-checked. A ninth attribute, `echo`, is set by ingest's
//! echo linking, never here.
//!
//! [`Senders`] says who the sender is, and [`ProjectSenders`] says it per project, resolving the
//! event's repository to its project through the [`ProjectRoutes`]. With no authors listed, a
//! sender whose permission on the project's tracking tracker meets the trust permission is
//! MAINTAINER: [`ProjectSenders::look_up`] reads the permissions a delivery's classing needs
//! before [`normalise`] runs, and the [`LookedUp`] it gives classes with them. An unknown
//! permission, one still unread at the stop's deadline among them, trusts no one.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use mintswarm_config::{Trust, TrustPermission};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::{ProjectRecord, Tracker, TrackerRole};
use mintswarm_domain::tracker::{Login, RepoRole, is_bot};
use mintswarm_github::CHECK_RUN_ACTIONS;
use mintswarm_proto::watch::v1;
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio::time::Instant;

use super::WatchError;
use crate::projects::{ProjectRoutes, Route};
use crate::trust_permissions::{PermissionSource, TrackerRoles};

/// The kind of the events [`normalise`] builds.
pub const WEBHOOK_KIND: &str = "github.webhook";

/// The most bytes of GitHub-written text an [`v1::UntrustedText`] carries: 64 KiB.
pub const BODY_LIMIT: usize = 65_536;

/// One normalised delivery: the event, without `id` and `cursor`, which the store assigns, and
/// the verified raw body, unchanged, which the store keeps with it.
#[derive(Debug, Clone, PartialEq)]
pub struct Normalised {
    /// The event; its `GitHubWebhook.payload` is empty.
    pub event: v1::WatchEvent,
    /// The raw body, byte for byte as it was given.
    pub payload: Vec<u8>,
}

/// Who the plane knows by name: the trusted authors of a project's intake trust, which a
/// [`LocationTrustSource`](super::LocationTrustSource) reads at its settings location, and the
/// plane's own logins, with the intake trust's trust permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Senders {
    maintainers: Vec<Login>,
    own: Vec<Login>,
    permission: TrustPermission,
}

impl Default for Senders {
    /// No author, no own login, and the trust permission off.
    fn default() -> Self {
        Self::new(&Trust::default(), Vec::new())
    }
}

impl Senders {
    /// The senders `trust` names as authors, and `self_logins`, the plane's own logins, with
    /// the trust permission off.
    pub fn new(trust: &Trust, self_logins: Vec<Login>) -> Self {
        Self {
            maintainers: trust.authors.clone(),
            own: self_logins,
            permission: TrustPermission::Off,
        }
    }

    /// The senders with the trust permission `permission`.
    #[must_use]
    pub fn with_permission(mut self, permission: TrustPermission) -> Self {
        self.permission = permission;
        self
    }

    /// Whether `login`'s class waits on their permission: the author list is empty, the trust
    /// permission is not off, and `login` is not one of the plane's own logins.
    pub fn looks_up(&self, login: &str) -> bool {
        self.maintainers.is_empty()
            && self.permission != TrustPermission::Off
            && !self.own.iter().any(|own| own.0.eq_ignore_ascii_case(login))
    }

    /// How `login` is classed when their permission on the tracker is `role`, `None` for
    /// unknown: as [`Senders::classify`], raised to MAINTAINER when [`Senders::looks_up`] holds
    /// and the trust permission admits `role`.
    pub fn classify_with(&self, login: &str, bot: bool, role: Option<RepoRole>) -> v1::ActorClass {
        if self.looks_up(login) && role.is_some_and(|role| self.permission.admits(role)) {
            return v1::ActorClass::Maintainer;
        }
        self.classify(login, bot)
    }

    /// How `login` is classed: MAINTAINER for a trusted author, then SELF for one of the plane's
    /// own logins, then APP when `bot` is true, and PERSON otherwise.
    ///
    /// Logins are compared ASCII case-insensitively, as GitHub treats them.
    pub fn classify(&self, login: &str, bot: bool) -> v1::ActorClass {
        let named = |logins: &[Login]| logins.iter().any(|l| l.0.eq_ignore_ascii_case(login));
        if named(&self.maintainers) {
            v1::ActorClass::Maintainer
        } else if named(&self.own) {
            v1::ActorClass::Self_
        } else if bot {
            v1::ActorClass::App
        } else {
            v1::ActorClass::Person
        }
    }
}

/// How a delivery's sender is classed, given the delivery's repository as `owner/name`, empty
/// when it has none.
pub trait SenderClasses {
    /// The class of `login` on an event of `repository`; `bot` as for [`Senders::classify`].
    fn class_of(&self, repository: &str, login: &str, bot: bool) -> v1::ActorClass;
}

impl SenderClasses for Senders {
    /// [`Senders::classify`], whatever the repository.
    fn class_of(&self, _repository: &str, login: &str, bot: bool) -> v1::ActorClass {
        self.classify(login, bot)
    }
}

/// The senders of each project, shared between the trust loops that set them and the ingest that
/// reads them, with the routes that map an event's repository to its project. A clone is a
/// handle on the same table.
///
/// A repository no project names, an event without a repository, and every project until its
/// trust is loaded are classed with the base senders, which name the plane's own logins only.
///
/// Permissions are read only with a source ([`ProjectSenders::with_permissions`]), and only on
/// a tracking tracker of the project the event's repository routes to: on any other repository
/// a sender's permission is unknown.
#[derive(Clone, Default)]
pub struct ProjectSenders {
    base: Senders,
    routes: Arc<ProjectRoutes>,
    projects: Arc<RwLock<HashMap<ProjectId, Senders>>>,
    source: Option<Arc<dyn PermissionSource>>,
    trackers: Arc<HashMap<String, (ProjectId, Tracker)>>,
}

impl fmt::Debug for ProjectSenders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectSenders")
            .field("base", &self.base)
            .field("routes", &self.routes)
            .field("projects", &self.projects)
            .field("source", &self.source.is_some())
            .field("trackers", &self.trackers.len())
            .finish()
    }
}

impl ProjectSenders {
    /// A table with no project entry, classing every event with `base`, and resolving an
    /// event's repository to its project through `routes`.
    pub fn new(base: Senders, routes: ProjectRoutes) -> Self {
        Self {
            base,
            routes: Arc::new(routes),
            projects: Arc::default(),
            source: None,
            trackers: Arc::default(),
        }
    }

    /// The routes the table resolves repositories with.
    pub fn routes(&self) -> &ProjectRoutes {
        &self.routes
    }

    /// The table reading permissions from `source` on the tracking trackers of `records`,
    /// each by its GitHub locator, compared ASCII case-insensitively.
    #[must_use]
    pub fn with_permissions(
        mut self,
        source: Arc<dyn PermissionSource>,
        records: &[ProjectRecord],
    ) -> Self {
        let trackers = records
            .iter()
            .flat_map(|record| {
                record
                    .trackers()
                    .iter()
                    .filter(|tracker| {
                        tracker.role == TrackerRole::Tracking && tracker.kind == Host::Github
                    })
                    .map(|tracker| {
                        (
                            tracker.locator.to_ascii_lowercase(),
                            (record.id().clone(), tracker.clone()),
                        )
                    })
            })
            .collect();
        self.source = Some(source);
        self.trackers = Arc::new(trackers);
        self
    }

    /// Sets the senders of `project` to the authors `trust` names and the trust permission
    /// `permission`, with the base's own logins, replacing any earlier entry.
    pub fn set(&self, project: &ProjectId, trust: &Trust, permission: TrustPermission) {
        let senders = Senders::new(trust, self.base.own.clone()).with_permission(permission);
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.projects
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.clone(), senders);
    }

    /// Where permissions on `repository`, a GitHub `owner/name`, are read: only when the table
    /// has a source and `repository` is a tracking tracker of the project it routes to.
    pub fn roles(&self, repository: &str) -> Option<TrackerRoles> {
        let source = self.source.as_ref()?;
        let Route::Project(project) = self.routes.route(Host::Github, repository) else {
            return None;
        };
        let (owner, tracker) = self.trackers.get(&repository.to_ascii_lowercase())?;
        (owner == project).then(|| TrackerRoles {
            source: Arc::clone(source),
            project: project.clone(),
            tracker: tracker.clone(),
        })
    }

    /// The senders an event of `repository` is classed with: its project's, or the base's.
    fn senders_of(&self, repository: &str) -> Senders {
        if let Route::Project(project) = self.routes.route(Host::Github, repository) {
            let projects = self.projects.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(senders) = projects.get(project) {
                return senders.clone();
            }
        }
        self.base.clone()
    }

    /// The classes of the delivery of `event` with the raw `body`: the permissions of its
    /// `sender` and of its body's author are read first, each only when its project's senders
    /// look it up ([`Senders::looks_up`]) and [`ProjectSenders::roles`] gives a tracker to read
    /// on. The delivery's lookups share [`LOOKUP_BUDGET`] from the start of the call, cut sooner
    /// by [`APPEND_ALLOWANCE`] before `deadline`, and before the deadline `stop` is marked with
    /// once a stop begins, even while a lookup is in flight; a lookup still pending when the
    /// earliest of them passes is unknown, and the allowance is left for the delivery's append.
    /// A body that is not a JSON object reads nothing, and [`normalise`] refuses it.
    pub async fn look_up(
        &self,
        event: &str,
        body: &[u8],
        deadline: Option<Instant>,
        stop: Option<&StopMark>,
    ) -> LookedUp {
        let budget = Instant::now() + LOOKUP_BUDGET;
        let limit = deadline.map_or(budget, |deadline| before_append(deadline).min(budget));
        let mut looked = LookedUp {
            senders: self.clone(),
            classed: None,
            roles: HashMap::new(),
        };
        let Ok(Value::Object(payload)) = serde_json::from_slice::<Value>(body) else {
            return looked;
        };
        let repository = full_name(payload.get("repository")).unwrap_or_default();
        let senders = self.senders_of(repository);
        let action = text_at(payload.get("action")).unwrap_or_default();
        let item = Item::of(event, action, &payload);
        let author = body_source(event, &payload, item.object)
            .filter(|source| text_at(source.get("body")).is_some())
            .filter(|_| !is_transfer(action, &payload))
            .and_then(|source| text_at(source.get("user")?.get("login")));
        let logins = text_at(payload.get("sender").and_then(|s| s.get("login")))
            .into_iter()
            .chain(author)
            .filter(|login| !login.is_empty() && senders.looks_up(login));
        let roles = self.roles(repository);
        for login in logins {
            let lower = login.to_ascii_lowercase();
            if looked.roles.contains_key(&lower) {
                continue;
            }
            let Some(roles) = roles.as_ref() else {
                break;
            };
            let login = Login(login.to_owned());
            let role = within(limit, stop.cloned(), roles.role(&login)).await;
            looked.roles.insert(lower, role);
        }
        looked.classed = Some((repository.to_owned(), senders));
        looked
    }
}

/// How long the permission lookups of one delivery may take together in
/// [`ProjectSenders::look_up`], from its start: past it a pending lookup is unknown, so one slow
/// read never holds the deliveries queued behind it.
pub const LOOKUP_BUDGET: Duration = Duration::from_secs(5);

/// How long before a stop's deadline [`ProjectSenders::look_up`] ends a delivery's lookups, so
/// that its append can still be done by that deadline and the delivery is stored with the
/// sender unknown rather than left undrained.
pub const APPEND_ALLOWANCE: Duration = Duration::from_secs(1);

/// The mark a stop sets with its drain deadline, `None` while deliveries are still taken.
pub type StopMark = watch::Receiver<Option<Instant>>;

/// [`APPEND_ALLOWANCE`] before `deadline`.
fn before_append(deadline: Instant) -> Instant {
    deadline.checked_sub(APPEND_ALLOWANCE).unwrap_or(deadline)
}

/// The role `read` gives, or `None` when `limit` comes first, or [`APPEND_ALLOWANCE`] before
/// the deadline `stop` is marked with, once it is.
async fn within<F>(limit: Instant, stop: Option<StopMark>, read: F) -> Option<RepoRole>
where
    F: Future<Output = Option<RepoRole>>,
{
    let stopped = async move {
        let Some(mut stop) = stop else {
            return std::future::pending().await;
        };
        let Ok(mark) = stop.wait_for(Option::is_some).await.map(|mark| *mark) else {
            return std::future::pending().await;
        };
        tokio::time::sleep_until(mark.map_or_else(Instant::now, before_append)).await;
    };
    tokio::select! {
        role = read => role,
        () = tokio::time::sleep_until(limit) => None,
        () = stopped => None,
    }
}

/// The classes of one delivery, with the permissions [`ProjectSenders::look_up`] read for it.
#[derive(Debug, Clone)]
pub struct LookedUp {
    senders: ProjectSenders,
    /// The delivery's repository and the senders it was looked up with.
    classed: Option<(String, Senders)>,
    /// The roles read, by login in ASCII lower case; `None` for unknown.
    roles: HashMap<String, Option<RepoRole>>,
}

impl SenderClasses for LookedUp {
    /// The class by the senders the lookup used, raised to MAINTAINER by a role it read that the
    /// trust permission admits ([`Senders::classify_with`]); any other repository is classed by
    /// the table, with no role.
    fn class_of(&self, repository: &str, login: &str, bot: bool) -> v1::ActorClass {
        match &self.classed {
            Some((looked, senders)) if looked == repository => {
                let role = self
                    .roles
                    .get(&login.to_ascii_lowercase())
                    .copied()
                    .flatten();
                senders.classify_with(login, bot, role)
            }
            _ => self.senders.class_of(repository, login, bot),
        }
    }
}

impl SenderClasses for ProjectSenders {
    /// The class by the senders of the project that `repository`, a GitHub `owner/name`,
    /// routes to, compared ASCII case-insensitively, or by the base senders when it routes to
    /// none or its project's trust is not loaded.
    fn class_of(&self, repository: &str, login: &str, bot: bool) -> v1::ActorClass {
        if let Route::Project(project) = self.routes.route(Host::Github, repository) {
            let projects = self.projects.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(senders) = projects.get(project) {
                return senders.classify(login, bot);
            }
        }
        self.base.classify(login, bot)
    }
}

/// `text` as untrusted text: cut at the last UTF-8 boundary at or below [`BODY_LIMIT`] bytes
/// when it is longer, with `original_length` its byte length, saturating at `u32::MAX`.
pub fn untrusted(text: &str) -> v1::UntrustedText {
    untrusted_within(text, BODY_LIMIT)
}

/// `text` as untrusted text cut at the last UTF-8 boundary at or below `limit` bytes when it is
/// longer, with `original_length` its byte length, saturating at `u32::MAX`.
pub(crate) fn untrusted_within(text: &str, limit: usize) -> v1::UntrustedText {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    v1::UntrustedText {
        text: text[..end].to_owned(),
        truncated: end < text.len(),
        original_length: u32::try_from(text.len()).unwrap_or(u32::MAX),
    }
}

/// Normalises the delivery `delivery` (X-GitHub-Delivery) of event `event` (X-GitHub-Event)
/// with the verified raw `body`, classing its sender with `senders` by the payload's repository.
///
/// A field the payload omits leaves its output empty. Fails only for an empty `delivery` or
/// `event`, or a body that is not a JSON object.
pub fn normalise(
    delivery: &str,
    event: &str,
    body: Vec<u8>,
    senders: &impl SenderClasses,
) -> Result<Normalised, WatchError> {
    if delivery.is_empty() {
        return Err(WatchError::Payload("the delivery id is empty".to_owned()));
    }
    if event.is_empty() {
        return Err(WatchError::Payload("the event name is empty".to_owned()));
    }
    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|error| WatchError::Payload(format!("the body is not JSON: {error}")))?;
    let Some(payload) = parsed.as_object() else {
        return Err(WatchError::Payload(
            "the body is not a JSON object".to_owned(),
        ));
    };

    let action = text_at(payload.get("action"))
        .unwrap_or_default()
        .to_owned();
    let item = Item::of(event, &action, payload);
    let subject = v1::Subject {
        repository: payload
            .get("repository")
            .and_then(|r| text_at(r.get("full_name")))
            .unwrap_or_default()
            .to_owned(),
        item_kind: item.kind.into(),
        number: item
            .object
            .and_then(|o| o.get("number")?.as_u64())
            .unwrap_or(0),
        url: item
            .object
            .and_then(|o| text_at(o.get("html_url")))
            .unwrap_or_default()
            .to_owned(),
        title: item
            .object
            .and_then(|o| text_at(o.get("title")))
            .map(untrusted),
        ..v1::Subject::default()
    };
    let sender = actor(payload.get("sender"), &subject.repository, senders);
    let summary = summary(event, &action, &subject, &sender.login);
    let source = body_source(event, payload, item.object);
    let text = source.and_then(|source| text_at(source.get("body")));

    let webhook = v1::GitHubWebhook {
        delivery: delivery.to_owned(),
        event: event.to_owned(),
        action: action.clone(),
        body: text.map(untrusted),
        detail: detail(event, &action, payload),
        payload: Vec::new(),
        dependency: dependency(event, &action, payload),
        body_author: text
            .and(source)
            .filter(|_| !is_transfer(&action, payload))
            .and_then(|source| source.get("user"))
            .filter(|user| text_at(user.get("login")).is_some())
            .map(|user| actor(Some(user), &subject.repository, senders)),
    };

    let event = v1::WatchEvent {
        kind: WEBHOOK_KIND.to_owned(),
        parties: item.object.map(parties).unwrap_or_default(),
        attributes: facts(event, &action, payload)
            .into_iter()
            .chain([
                ("event".to_owned(), event.to_owned()),
                ("action".to_owned(), action),
            ])
            .collect(),
        subject: Some(subject),
        actor: Some(sender),
        summary,
        body: Some(v1::watch_event::Body::GithubWebhook(webhook)),
        ..v1::WatchEvent::default()
    };
    Ok(Normalised {
        event,
        payload: body,
    })
}

/// The item a payload is about, and its kind.
struct Item<'a> {
    object: Option<&'a Map<String, Value>>,
    kind: v1::ItemKind,
}

impl<'a> Item<'a> {
    /// `pull_request`, else `issue`, else, for an `issue_dependencies` delivery, the issue on the
    /// repository's side: `blocked_issue` for a `blocked_by_*` action and `blocking_issue` for a
    /// `blocking_*` one. A pull request for `pull_request` and for an issue that has a
    /// `pull_request` key, otherwise an issue. With none, no item and kind NONE.
    fn of(event: &str, action: &str, payload: &'a Map<String, Value>) -> Self {
        if let Some(object) = payload.get("pull_request").and_then(Value::as_object) {
            return Self {
                object: Some(object),
                kind: v1::ItemKind::PullRequest,
            };
        }
        let side = if payload.contains_key("issue") {
            Some("issue")
        } else if event != "issue_dependencies" {
            None
        } else if action.starts_with("blocked_by_") {
            Some("blocked_issue")
        } else if action.starts_with("blocking_") {
            Some("blocking_issue")
        } else {
            None
        };
        match side.and_then(|key| payload.get(key)?.as_object()) {
            Some(object) => Self {
                object: Some(object),
                kind: if object.contains_key("pull_request") {
                    v1::ItemKind::PullRequest
                } else {
                    v1::ItemKind::Issue
                },
            },
            None => Self {
                object: None,
                kind: v1::ItemKind::None,
            },
        }
    }
}

/// For an `issue_dependencies` delivery, both sides of the link, each set only when the payload
/// names its issue's number.
///
/// A side's repository is its `<side>_repo` object's `full_name` when the payload has one.
/// Otherwise it is the delivery's `repository` for the delivery's own side (blocked for a
/// `blocked_by_*` action, blocking for a `blocking_*` one), and the `<owner>/<name>` of the
/// issue's own `repository_url` (`…/repos/<owner>/<name>`) for the far side. With none of these
/// it is empty, so a side never names the other side's repository.
fn dependency(
    event: &str,
    action: &str,
    payload: &Map<String, Value>,
) -> Option<v1::IssueDependency> {
    if event != "issue_dependencies" {
        return None;
    }
    let side = |issue: &str, repo: &str, own: bool| {
        let object = payload.get(issue)?;
        let number = object.get("number")?.as_u64()?;
        let repository = full_name(payload.get(repo))
            .or_else(|| {
                if own {
                    full_name(payload.get("repository"))
                } else {
                    text_at(object.get("repository_url")).and_then(repository_of_url)
                }
            })
            .unwrap_or_default();
        Some(v1::ItemRef {
            repository: repository.to_owned(),
            number,
        })
    };
    Some(v1::IssueDependency {
        blocked: side(
            "blocked_issue",
            "blocked_issue_repo",
            action.starts_with("blocked_by_"),
        ),
        blocking: side(
            "blocking_issue",
            "blocking_issue_repo",
            action.starts_with("blocking_"),
        ),
    })
}

/// The `full_name` of a repository object, when it has one.
fn full_name(object: Option<&Value>) -> Option<&str> {
    text_at(object?.get("full_name"))
}

/// The `<owner>/<name>` that an API repository URL, `…/repos/<owner>/<name>`, ends in; `None`
/// for any other shape.
fn repository_of_url(url: &str) -> Option<&str> {
    let (_, path) = url.rsplit_once("/repos/")?;
    let (owner, name) = path.split_once('/')?;
    let valid = |part: &str| !part.is_empty() && !part.contains('/');
    (valid(owner) && valid(name)).then_some(path)
}

/// The string at `value`, when it is one.
fn text_at(value: Option<&Value>) -> Option<&str> {
    value?.as_str()
}

/// A payload's account, the sender or a text's `user`, as an actor: its login and id, BOT when
/// [`is_bot`] holds (a `Bot` type, or a `[bot]` login in any case), and its class on an event of
/// `repository`.
fn actor(account: Option<&Value>, repository: &str, senders: &impl SenderClasses) -> v1::Actor {
    let login = account
        .and_then(|s| text_at(s.get("login")))
        .unwrap_or_default();
    let id = match account.and_then(|s| s.get("id")) {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let bot = is_bot(login, account.and_then(|s| text_at(s.get("type"))));
    v1::Actor {
        login: login.to_owned(),
        id,
        r#type: if bot {
            v1::ActorType::Bot
        } else {
            v1::ActorType::User
        }
        .into(),
        class: senders.class_of(repository, login, bot).into(),
    }
}

/// The item's author, every assignee and every requested reviewer.
fn parties(item: &Map<String, Value>) -> Vec<v1::Party> {
    let party = |user: &Value, role: &str| {
        text_at(user.get("login")).map(|login| v1::Party {
            login: login.to_owned(),
            role: role.to_owned(),
        })
    };
    let all = |key: &str, role: &'static str| {
        item.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(move |user| party(user, role))
    };
    item.get("user")
        .and_then(|user| party(user, "author"))
        .into_iter()
        .chain(all("assignees", "assignee"))
        .chain(all("requested_reviewers", "requested_reviewer"))
        .collect()
}

/// The object whose `body` is the event's body, one per event family, with no fallback: the
/// comment, the review, or the item for `issues` and `pull_request`.
fn body_source<'a>(
    event: &str,
    payload: &'a Map<String, Value>,
    item: Option<&'a Map<String, Value>>,
) -> Option<&'a Map<String, Value>> {
    match event {
        "issue_comment" | "pull_request_review_comment" => {
            payload.get("comment").and_then(Value::as_object)
        }
        "pull_request_review" => payload.get("review").and_then(Value::as_object),
        "issues" | "pull_request" => item,
        _ => None,
    }
}

/// Whether an `opened` delivery announces an existing issue, transferred to the repository, and
/// not a new text: it carries `changes`, which names the old issue, and an ordinary opening has
/// none. Its sender is who transferred the issue, and the text may have been edited before.
fn is_transfer(action: &str, payload: &Map<String, Value>) -> bool {
    action == "opened" && payload.get("changes").is_some_and(|c| !c.is_null())
}

/// The nine detail values, each set only when the payload has it: `review_state`, for a
/// `pull_request_review`; `merged`, for a closed `pull_request`; `label`, for a `labeled` or
/// `unlabeled` action; `check_conclusion`, for a completed `check_suite` or `check_run`;
/// `pull_requests`, for a completed `check_suite`: the decimal numbers of
/// `check_suite.pull_requests[].number` joined by `,`, set only when there is one;
/// `head_branch`, for any `check_suite`: `check_suite.head_branch` when it passes
/// [`branch_form`]; and `ref`, for a `push` whose `ref` is `refs/heads/<name>`: `<name>` when it
/// passes [`branch_form`]; and `base_changed`, `true`, for a `pull_request` `edited` whose
/// payload has `changes.base`, a retarget; and `external_id`, for a `check_run` click (a
/// `requested_action` or `rerequested`): `check_run.external_id` as given, when it is a string,
/// the poster's text. The branch names are form-checked only and stay untrusted text.
fn detail(
    event: &str,
    action: &str,
    payload: &Map<String, Value>,
) -> HashMap<String, v1::UntrustedText> {
    let mut detail = HashMap::new();
    let mut set = |key: &str, value: Option<&str>| {
        if let Some(value) = value {
            detail.insert(key.to_owned(), untrusted(value));
        }
    };
    if event == "pull_request_review" {
        set(
            "review_state",
            payload.get("review").and_then(|r| text_at(r.get("state"))),
        );
    }
    if event == "pull_request" && action == "closed" {
        let merged = payload
            .get("pull_request")
            .and_then(|pr| pr.get("merged")?.as_bool());
        set("merged", merged.map(|m| if m { "true" } else { "false" }));
    }
    if action == "labeled" || action == "unlabeled" {
        set(
            "label",
            payload.get("label").and_then(|l| text_at(l.get("name"))),
        );
    }
    if matches!(event, "check_suite" | "check_run") && action == "completed" {
        set(
            "check_conclusion",
            payload
                .get(event)
                .and_then(|c| text_at(c.get("conclusion"))),
        );
    }
    if event == "check_suite" && action == "completed" {
        set(
            "pull_requests",
            pull_request_numbers(payload.get("check_suite"))
                .as_ref()
                .map(|(joined, _)| joined.as_str()),
        );
    }
    if is_click(event, action) {
        set(
            "external_id",
            payload
                .get("check_run")
                .and_then(|run| text_at(run.get("external_id"))),
        );
    }
    if event == "check_suite" {
        set(
            "head_branch",
            payload
                .get("check_suite")
                .and_then(|suite| text_at(suite.get("head_branch")))
                .and_then(branch_form),
        );
    }
    if event == "pull_request" && action == "edited" {
        let retarget = payload
            .get("changes")
            .and_then(|changes| changes.get("base"))
            .is_some();
        set("base_changed", retarget.then_some("true"));
    }
    if event == "push" {
        set(
            "ref",
            text_at(payload.get("ref"))
                .and_then(|name| name.strip_prefix("refs/heads/"))
                .and_then(branch_form),
        );
    }
    detail
}

/// The most pull request numbers the `pull_requests` attribute carries; with more, the attribute
/// is left out.
const PULL_REQUESTS_LIMIT: usize = 64;

/// The decimal numbers of the check object's `pull_requests[].number` that are unsigned
/// integers, joined by `,`, with how many there are; `None` when there is none.
fn pull_request_numbers(object: Option<&Value>) -> Option<(String, usize)> {
    let numbers: Vec<String> = object
        .and_then(|object| object.get("pull_requests")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(|pr| pr.get("number")?.as_u64())
        .map(|number| number.to_string())
        .collect();
    (!numbers.is_empty()).then(|| (numbers.join(","), numbers.len()))
}

/// GitHub's closed set of check conclusions.
const CONCLUSIONS: &[&str] = &[
    "success",
    "failure",
    "neutral",
    "cancelled",
    "skipped",
    "timed_out",
    "action_required",
    "stale",
    "startup_failure",
];

/// The review states a submitted review can carry.
const REVIEW_STATES: &[&str] = &["approved", "changes_requested", "commented", "dismissed"];

/// `value` when it is exactly one of `set`, and `other` otherwise; matched exactly, with no case
/// folding.
fn closed_set<'a>(value: &'a str, set: &[&str]) -> &'a str {
    if set.contains(&value) { value } else { "other" }
}

/// Whether a delivery is a `check_run` click: a button's `requested_action` or a re-run's
/// `rerequested`.
fn is_click(event: &str, action: &str) -> bool {
    event == "check_run" && matches!(action, "requested_action" | "rerequested")
}

/// `identifier` when it is exactly one of the identifiers of [`CHECK_RUN_ACTIONS`], matched with
/// no case folding and no trimming; `None` otherwise, never `other`.
fn known_action(identifier: &str) -> Option<&str> {
    CHECK_RUN_ACTIONS
        .iter()
        .any(|action| action.identifier == identifier)
        .then_some(identifier)
}

/// `value` when it is exactly 40 characters, each `0`-`9` or `a`-`f`.
pub(super) fn sha40(value: &str) -> Option<&str> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    (value.len() == 40 && value.bytes().all(hex)).then_some(value)
}

/// `name` when it is 1 to 255 bytes, each ASCII `[A-Za-z0-9._/-]`, starts with neither `-` nor
/// `/`, and holds no `..`.
pub(super) fn branch_form(name: &str) -> Option<&str> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"._/-".contains(&b);
    let valid = (1..=255).contains(&name.len())
        && name.bytes().all(allowed)
        && !name.starts_with(['-', '/'])
        && !name.contains("..");
    valid.then_some(name)
}

/// `slug` when it is 1 to 255 bytes, each ASCII `[a-z0-9-]`, and does not start with `-`: the
/// form of a GitHub App slug.
fn slug_form(slug: &str) -> Option<&str> {
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    let valid =
        (1..=255).contains(&slug.len()) && slug.bytes().all(allowed) && !slug.starts_with('-');
    valid.then_some(slug)
}

/// `name` when it is 1 to 255 bytes, each printable ASCII from 0x20 to 0x7e.
fn check_name_form(name: &str) -> Option<&str> {
    let valid = (1..=255).contains(&name.len()) && name.bytes().all(|b| (0x20..=0x7e).contains(&b));
    valid.then_some(name)
}

/// `url` when it is `https://` and 1 to 300 bytes, each ASCII `[A-Za-z0-9./#_?=&%~+-]`: the form
/// the session plugin shows of a web address.
fn url_form(url: &str) -> Option<&str> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"./#_?=&%~+-".contains(&b);
    let rest = url.strip_prefix("https://")?;
    ((1..=300).contains(&rest.len()) && rest.bytes().all(allowed)).then_some(url)
}

/// The validated attributes beside `event` and `action`, each set only when its value passes
/// its check:
///
/// - `conclusion`, for a completed `check_suite` or `check_run`: its `conclusion` through
///   [`closed_set`] with [`CONCLUSIONS`], when it is a string;
/// - `head_sha`, for a `push` that deletes nothing (neither `deleted: true` nor an all-zero
///   `after`): its `after`, and for any `check_suite` and a `check_run` click (a
///   `requested_action` or `rerequested`): its `head_sha`, all through [`sha40`];
/// - `pull_requests`, for a completed `check_suite` and a `check_run` click: the decimal numbers
///   of the suite's or run's `pull_requests[].number` that are unsigned integers, joined by `,`,
///   when there are from one to [`PULL_REQUESTS_LIMIT`] of them;
/// - `review_state`, for a submitted `pull_request_review`: its `review.state` through
///   [`closed_set`] with [`REVIEW_STATES`], when it is a string;
/// - `app`, for a completed `check_suite` or `check_run` and a `check_run` click: the
///   delivering App's slug, its `app.slug`, through [`slug_form`];
/// - `check_name`, for a completed `check_run` and a `check_run` click: the run's `name` through
///   [`check_name_form`];
/// - `action_identifier`, for a `check_run` `requested_action`: the clicked button's
///   `requested_action.identifier` through [`known_action`];
/// - `comment_url`, for an `issue_comment`, a `pull_request_review` and a
///   `pull_request_review_comment`: the `html_url` of its comment or review, through
///   [`url_form`].
fn facts(event: &str, action: &str, payload: &Map<String, Value>) -> HashMap<String, String> {
    let mut facts = HashMap::new();
    let mut set = |key: &str, value: Option<&str>| {
        if let Some(value) = value {
            facts.insert(key.to_owned(), value.to_owned());
        }
    };
    let completed = action == "completed";
    if matches!(event, "check_suite" | "check_run") && completed {
        set(
            "conclusion",
            payload
                .get(event)
                .and_then(|c| text_at(c.get("conclusion")))
                .map(|value| closed_set(value, CONCLUSIONS)),
        );
        set(
            "app",
            payload
                .get(event)
                .and_then(|c| c.get("app"))
                .and_then(|a| text_at(a.get("slug")))
                .and_then(slug_form),
        );
    }
    if event == "check_run" && completed {
        set(
            "check_name",
            payload
                .get("check_run")
                .and_then(|c| text_at(c.get("name")))
                .and_then(check_name_form),
        );
    }
    if event == "push" {
        let deleted = payload.get("deleted").and_then(Value::as_bool) == Some(true);
        let after = text_at(payload.get("after")).filter(|after| after.bytes().any(|b| b != b'0'));
        set("head_sha", after.filter(|_| !deleted).and_then(sha40));
    }
    if event == "check_suite" {
        let suite = payload.get("check_suite");
        set(
            "head_sha",
            suite
                .and_then(|s| text_at(s.get("head_sha")))
                .and_then(sha40),
        );
        if completed {
            set(
                "pull_requests",
                pull_request_numbers(suite)
                    .as_ref()
                    .filter(|(_, count)| *count <= PULL_REQUESTS_LIMIT)
                    .map(|(joined, _)| joined.as_str()),
            );
        }
    }
    if is_click(event, action) {
        let run = payload.get("check_run");
        set(
            "app",
            run.and_then(|r| r.get("app"))
                .and_then(|a| text_at(a.get("slug")))
                .and_then(slug_form),
        );
        set(
            "check_name",
            run.and_then(|r| text_at(r.get("name")))
                .and_then(check_name_form),
        );
        set(
            "head_sha",
            run.and_then(|r| text_at(r.get("head_sha"))).and_then(sha40),
        );
        set(
            "pull_requests",
            pull_request_numbers(run)
                .as_ref()
                .filter(|(_, count)| *count <= PULL_REQUESTS_LIMIT)
                .map(|(joined, _)| joined.as_str()),
        );
        if action == "requested_action" {
            set(
                "action_identifier",
                payload
                    .get("requested_action")
                    .and_then(|r| text_at(r.get("identifier")))
                    .and_then(known_action),
            );
        }
    }
    if event == "pull_request_review" && action == "submitted" {
        set(
            "review_state",
            payload
                .get("review")
                .and_then(|r| text_at(r.get("state")))
                .map(|value| closed_set(value, REVIEW_STATES)),
        );
    }
    // With no item, the source is a comment or a review, or nothing.
    set(
        "comment_url",
        body_source(event, payload, None)
            .and_then(|source| text_at(source.get("html_url")))
            .and_then(url_form),
    );
    facts
}

/// `github.webhook <event>[.<action>] <repository>[#<number>] by <login>`, from structured
/// fields only, each through [`identifier`].
fn summary(event: &str, action: &str, subject: &v1::Subject, login: &str) -> String {
    let mut line = format!("{WEBHOOK_KIND} {}", identifier(event));
    if !action.is_empty() {
        line.push('.');
        line.push_str(identifier(action));
    }
    if !subject.repository.is_empty() {
        line.push(' ');
        line.push_str(identifier(&subject.repository));
    }
    if subject.number != 0 {
        line.push_str(&format!("#{}", subject.number));
    }
    if !login.is_empty() {
        line.push_str(" by ");
        line.push_str(identifier(login));
    }
    line
}

/// `value` when every character is ASCII alphanumeric or one of `-_./[]`, and `?` otherwise, so
/// no free text reaches the summary.
pub(super) fn identifier(value: &str) -> &str {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-_./[]".contains(c);
    if value.chars().all(allowed) {
        value
    } else {
        "?"
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_config::{Trust, TrustPermission};
    use mintswarm_domain::ids::ProjectId;
    use mintswarm_domain::tracker::Login;
    use mintswarm_proto::watch::v1::ActorClass;

    use super::{ProjectSenders, SenderClasses, Senders};
    use crate::projects::ProjectRoutes;
    use crate::testing::project::record;

    fn login(name: &str) -> Login {
        Login(name.to_owned())
    }

    fn widgets() -> ProjectId {
        ProjectId("widgets".to_owned())
    }

    /// Routes of project `widgets`, with code repository `Acme/Widgets` and tracker
    /// `acme/issues`, and of `gadgets`, with `acme/gadgets`.
    fn routes() -> ProjectRoutes {
        ProjectRoutes::new(&[
            record("widgets", &[("Acme/Widgets", "main")], "acme/issues"),
            record("gadgets", &[("acme/gadgets", "main")], "acme/gadgets"),
        ])
        .expect("no repository is shared")
    }

    fn table() -> ProjectSenders {
        let senders = ProjectSenders::new(
            Senders::new(&Trust::default(), vec![login("plane")]),
            routes(),
        );
        let trust = Trust {
            authors: vec![login("alice")],
            ..Trust::default()
        };
        senders.set(&widgets(), &trust, TrustPermission::Off);
        senders
    }

    #[test]
    fn a_project_is_looked_up_by_any_of_its_repositories_in_any_case() {
        let senders = table();
        for repository in [
            "acme/widgets",
            "ACME/WIDGETS",
            "Acme/Widgets",
            "acme/issues",
        ] {
            assert_eq!(
                senders.class_of(repository, "alice", false),
                ActorClass::Maintainer,
                "{repository}"
            );
            assert_eq!(
                senders.class_of(repository, "plane", false),
                ActorClass::Self_,
                "{repository}"
            );
        }
    }

    #[test]
    fn an_unknown_or_empty_repository_or_an_unloaded_project_falls_back_to_the_base() {
        let senders = table();
        for repository in ["acme/other", "", "acme/gadgets"] {
            assert_eq!(
                senders.class_of(repository, "alice", false),
                ActorClass::Person,
                "{repository:?}"
            );
            assert_eq!(
                senders.class_of(repository, "plane", false),
                ActorClass::Self_,
                "{repository:?}"
            );
            assert_eq!(
                senders.class_of(repository, "ci[bot]", true),
                ActorClass::App,
                "{repository:?}"
            );
        }
    }

    #[test]
    fn a_clone_shares_the_table() {
        let senders = ProjectSenders::new(Senders::default(), routes());
        let handle = senders.clone();
        let trust = Trust {
            authors: vec![login("bob")],
            ..Trust::default()
        };
        handle.set(
            &ProjectId("gadgets".to_owned()),
            &trust,
            TrustPermission::Off,
        );
        assert_eq!(
            senders.class_of("acme/gadgets", "bob", false),
            ActorClass::Maintainer
        );
    }

    #[test]
    fn plain_senders_ignore_the_repository() {
        let senders = Senders::new(
            &Trust {
                authors: vec![login("alice")],
                ..Trust::default()
            },
            Vec::new(),
        );
        assert_eq!(
            senders.class_of("any/repo", "alice", false),
            ActorClass::Maintainer
        );
        assert_eq!(senders.class_of("", "alice", false), ActorClass::Maintainer);
    }
}
