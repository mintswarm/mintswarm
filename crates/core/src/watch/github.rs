//! The `github.webhook` normaliser and the sender classifier (design 5.3, 6.3, B4).
//!
//! [`normalise`] turns one verified GitHub delivery into a [`v1::WatchEvent`] whose body is a
//! complete [`v1::GitHubWebhook`], and hands the raw body back beside it for the store. Every
//! GitHub-written string travels as [`v1::UntrustedText`]; the summary is built only from
//! structured fields. An `issue_dependencies` delivery is about the issue in its `repository`,
//! and its [`v1::IssueDependency`] names the blocked and the blocking issue with their
//! repositories. A completed `check_suite` names its pull requests by number in the `detail`
//! key `pull_requests`, since it has no subject number. [`Senders`] says who the sender is,
//! and [`ProjectSenders`] says it per project, resolving the event's repository to its project
//! through the [`ProjectRoutes`].

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use mintswarm_config::Trust;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::tracker::{Login, is_bot};
use mintswarm_proto::watch::v1;
use serde_json::{Map, Value};

use super::WatchError;
use crate::projects::{ProjectRoutes, Route};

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

/// Who the plane knows by name: the trusted authors, read from `tracker.ingest.trusted.authors`,
/// and the plane's own logins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Senders {
    maintainers: Vec<Login>,
    own: Vec<Login>,
}

impl Senders {
    /// The senders `trust` names as authors, and `self_logins`, the plane's own logins.
    pub fn new(trust: &Trust, self_logins: Vec<Login>) -> Self {
        Self {
            maintainers: trust.authors.clone(),
            own: self_logins,
        }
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
#[derive(Debug, Clone, Default)]
pub struct ProjectSenders {
    base: Senders,
    routes: Arc<ProjectRoutes>,
    projects: Arc<RwLock<HashMap<ProjectId, Senders>>>,
}

impl ProjectSenders {
    /// A table with no project entry, classing every event with `base`, and resolving an
    /// event's repository to its project through `routes`.
    pub fn new(base: Senders, routes: ProjectRoutes) -> Self {
        Self {
            base,
            routes: Arc::new(routes),
            projects: Arc::default(),
        }
    }

    /// The routes the table resolves repositories with.
    pub fn routes(&self) -> &ProjectRoutes {
        &self.routes
    }

    /// Sets the senders of `project` to the authors `trust` names, with the base's own logins,
    /// replacing any earlier entry.
    pub fn set(&self, project: &ProjectId, trust: &Trust) {
        let senders = Senders::new(trust, self.base.own.clone());
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.projects
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.clone(), senders);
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
    let mut end = text.len().min(BODY_LIMIT);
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
    let actor = actor(payload.get("sender"), &subject.repository, senders);
    let summary = summary(event, &action, &subject, &actor.login);

    let webhook = v1::GitHubWebhook {
        delivery: delivery.to_owned(),
        event: event.to_owned(),
        action: action.clone(),
        body: body_source(event, payload, item.object)
            .and_then(|source| text_at(source.get("body")))
            .map(untrusted),
        detail: detail(event, &action, payload),
        payload: Vec::new(),
        dependency: dependency(event, &action, payload),
    };

    let event = v1::WatchEvent {
        kind: WEBHOOK_KIND.to_owned(),
        parties: item.object.map(parties).unwrap_or_default(),
        attributes: HashMap::from([
            ("event".to_owned(), event.to_owned()),
            ("action".to_owned(), action),
        ]),
        subject: Some(subject),
        actor: Some(actor),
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

/// The sender as an actor: its login and id, BOT when [`is_bot`] holds (a `Bot` type, or a
/// `[bot]` login in any case), and its class on an event of `repository`.
fn actor(sender: Option<&Value>, repository: &str, senders: &impl SenderClasses) -> v1::Actor {
    let login = sender
        .and_then(|s| text_at(s.get("login")))
        .unwrap_or_default();
    let id = match sender.and_then(|s| s.get("id")) {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let bot = is_bot(login, sender.and_then(|s| text_at(s.get("type"))));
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

/// The five detail values, each set only when the payload has it: `review_state`, `merged`,
/// `label`, `check_conclusion` and, for a completed `check_suite`, `pull_requests`: the decimal
/// numbers of `check_suite.pull_requests[].number` joined by `,`, set only when there is one.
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
        let numbers: Vec<String> = payload
            .get("check_suite")
            .and_then(|suite| suite.get("pull_requests")?.as_array())
            .into_iter()
            .flatten()
            .filter_map(|pr| pr.get("number")?.as_u64())
            .map(|number| number.to_string())
            .collect();
        if !numbers.is_empty() {
            set("pull_requests", Some(&numbers.join(",")));
        }
    }
    detail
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
fn identifier(value: &str) -> &str {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-_./[]".contains(c);
    if value.chars().all(allowed) {
        value
    } else {
        "?"
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_config::Trust;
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
        senders.set(&widgets(), &trust);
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
        handle.set(&ProjectId("gadgets".to_owned()), &trust);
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
