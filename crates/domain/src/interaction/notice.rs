//! A notice: an interaction of a project, with no work item, that tells people of an event
//! without asking them to decide anything.
//!
//! Its source raises it under a [`NoticeKey`] it chooses for one occurrence. What it shows, the
//! [`NoticeContent`], is its record's subject, which its subject digest covers. Its key and its
//! [`Recipients`] sit beside the subject in the record. [`raise_rule`] decides what raising a key
//! does, and [`acknowledgeable`] whether a person may mark the notice as read.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::outcome::subject_sha256;
use super::{AnswerRefusal, Answerer};
use crate::tracker::RepoRole;

/// The outcome name of an acknowledged notice.
pub const ACKNOWLEDGED: &str = "acknowledged";

/// Why a notice's key, content or recipients were refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeError {
    /// The key is blank.
    BlankKey,
    /// The title is blank.
    BlankTitle,
    /// A recipient's login or team slug is blank.
    BlankRecipient,
    /// A stored subject is not a notice's content.
    Subject(String),
}

impl fmt::Display for NoticeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BlankKey => f.write_str("a notice's key is blank"),
            Self::BlankTitle => f.write_str("a notice's title is blank"),
            Self::BlankRecipient => f.write_str("a notice's recipient is blank"),
            Self::Subject(error) => write!(f, "a notice's subject: {error}"),
        }
    }
}

impl std::error::Error for NoticeError {}

/// The key a notice's source chooses for one occurrence, never blank. A project raises a key once:
/// raising it again while the notice is open replaces what it shows, and after it ended does
/// nothing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NoticeKey(String);

impl NoticeKey {
    /// The key `key`; [`NoticeError::BlankKey`] when it is blank.
    pub fn new(key: impl Into<String>) -> Result<Self, NoticeError> {
        let key = key.into();
        if key.trim().is_empty() {
            return Err(NoticeError::BlankKey);
        }
        Ok(Self(key))
    }

    /// The key as stored.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One fact a notice shows, as a labelled value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    /// What the value is.
    pub label: String,
    /// The value.
    pub value: String,
}

/// One link a notice shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    /// What it leads to.
    pub label: String,
    /// Where.
    pub url: String,
}

/// What a notice shows: its title, the facts, the links and whether it is an incident. Its subject,
/// `{"title", "facts", "links", "incident"}`, is what the subject digest covers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoticeContent {
    title: String,
    facts: Vec<Fact>,
    links: Vec<Link>,
    incident: bool,
}

impl NoticeContent {
    /// The content with `title`, which is not blank, `facts`, `links` and the incident mark;
    /// [`NoticeError::BlankTitle`] otherwise.
    pub fn new(
        title: impl Into<String>,
        facts: Vec<Fact>,
        links: Vec<Link>,
        incident: bool,
    ) -> Result<Self, NoticeError> {
        let title = title.into();
        if title.trim().is_empty() {
            return Err(NoticeError::BlankTitle);
        }
        Ok(Self {
            title,
            facts,
            links,
            incident,
        })
    }

    /// The title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The facts, in order.
    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }

    /// The links, in order.
    pub fn links(&self) -> &[Link] {
        &self.links
    }

    /// Whether it is an incident.
    pub fn incident(&self) -> bool {
        self.incident
    }

    /// The record's subject.
    pub fn to_subject(&self) -> Value {
        serde_json::json!({
            "title": self.title,
            "facts": self.facts,
            "links": self.links,
            "incident": self.incident,
        })
    }

    /// The content a record's `subject` holds; [`NoticeError::Subject`] for one that is not a
    /// notice's, and [`NoticeError::BlankTitle`] for a blank title.
    pub fn from_subject(subject: &Value) -> Result<Self, NoticeError> {
        let content: Self = serde_json::from_value(subject.clone())
            .map_err(|error| NoticeError::Subject(error.to_string()))?;
        Self::new(
            content.title,
            content.facts,
            content.links,
            content.incident,
        )
    }
}

/// Someone a notice is addressed to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recipient {
    /// A person, by tracker login.
    Person(String),
    /// A team, by its slug.
    Team(String),
}

/// Whom a notice is addressed to: logins and team slugs, each sorted and without duplicates,
/// compared without case. None means everyone in the project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recipients {
    logins: Vec<String>,
    teams: Vec<String>,
}

/// `names` sorted and without duplicates, compared without case; the first spelling of each is
/// kept. [`NoticeError::BlankRecipient`] for a blank one.
fn normalised(mut names: Vec<String>) -> Result<Vec<String>, NoticeError> {
    if names.iter().any(|name| name.trim().is_empty()) {
        return Err(NoticeError::BlankRecipient);
    }
    names.sort_by_cached_key(|name| name.to_lowercase());
    names.dedup_by(|later, earlier| later.to_lowercase() == earlier.to_lowercase());
    Ok(names)
}

impl Recipients {
    /// The recipients `recipients`, in any order.
    pub fn new(recipients: impl IntoIterator<Item = Recipient>) -> Result<Self, NoticeError> {
        let (mut logins, mut teams) = (Vec::new(), Vec::new());
        for recipient in recipients {
            match recipient {
                Recipient::Person(login) => logins.push(login),
                Recipient::Team(team) => teams.push(team),
            }
        }
        Self::from_parts(logins, teams)
    }

    /// The recipients of the `logins` and the team slugs `teams`, as a record stores them.
    pub fn from_parts(logins: Vec<String>, teams: Vec<String>) -> Result<Self, NoticeError> {
        Ok(Self {
            logins: normalised(logins)?,
            teams: normalised(teams)?,
        })
    }

    /// The logins, sorted without case.
    pub fn logins(&self) -> &[String] {
        &self.logins
    }

    /// The team slugs, sorted without case.
    pub fn teams(&self) -> &[String] {
        &self.teams
    }

    /// Whether nobody is named, so the notice is for everyone in the project.
    pub fn is_empty(&self) -> bool {
        self.logins.is_empty() && self.teams.is_empty()
    }

    /// Whether `login` is named, compared without case.
    pub fn names_login(&self, login: &str) -> bool {
        let login = login.to_lowercase();
        self.logins
            .iter()
            .any(|named| named.to_lowercase() == login)
    }

    /// Whether one of `teams` is named, compared without case.
    pub fn names_a_team_of(&self, teams: &[String]) -> bool {
        teams.iter().any(|team| {
            let team = team.to_lowercase();
            self.teams.iter().any(|named| named.to_lowercase() == team)
        })
    }
}

/// What a notice's record holds beside its content: its key and its recipients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeHeader {
    /// The key its source raised it under.
    pub key: NoticeKey,
    /// Whom it is addressed to.
    pub recipients: Recipients,
}

/// What a raise finds stored under its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoundNotice<'a> {
    /// The notice is open, showing `subject` to `recipients`.
    Open {
        /// Its record's subject.
        subject: &'a Value,
        /// Its recipients.
        recipients: &'a Recipients,
    },
    /// The notice has ended.
    Ended,
}

/// What raising a key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaiseAction {
    /// No notice has the key: one opens.
    Open,
    /// The open notice already shows this content to these recipients: nothing changes.
    Unchanged,
    /// The open notice shows something else: its content and recipients are replaced.
    Replace,
    /// The notice of the key has ended: nothing opens.
    Nothing,
}

/// What raising a key with `content` for `recipients` does, given what is `found` under the key.
pub fn raise_rule(
    found: Option<FoundNotice<'_>>,
    content: &NoticeContent,
    recipients: &Recipients,
) -> RaiseAction {
    match found {
        None => RaiseAction::Open,
        Some(FoundNotice::Ended) => RaiseAction::Nothing,
        Some(FoundNotice::Open {
            subject,
            recipients: stored,
        }) => {
            if *subject == content.to_subject() && stored == recipients {
                RaiseAction::Unchanged
            } else {
                RaiseAction::Replace
            }
        }
    }
}

/// The person who acknowledges a notice, with the facts their right rests on, which the caller
/// reads: their role on the project's repository and the recipient teams they belong to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acknowledger {
    /// Who, and where.
    pub answerer: Answerer,
    /// Their role on the repository.
    pub role: RepoRole,
    /// The slugs of the notice's recipient teams they belong to.
    pub teams: Vec<String>,
}

impl Acknowledger {
    /// Their tracker login, when known.
    fn login(&self) -> Option<&str> {
        match &self.answerer {
            Answerer::Identity { .. } => None,
            Answerer::Login { login, .. } | Answerer::Linked { login, .. } => Some(login),
        }
    }
}

/// Whether `acknowledger` may acknowledge a notice addressed to `recipients`: with write access,
/// as a recipient by login, compared without case, or as a member of a recipient team. Nobody is
/// named in a notice with no recipients, so only write access acknowledges it.
pub fn may_acknowledge(acknowledger: &Acknowledger, recipients: &Recipients) -> bool {
    acknowledger.role.can_write()
        || acknowledger
            .login()
            .is_some_and(|login| recipients.names_login(login))
        || recipients.names_a_team_of(&acknowledger.teams)
}

/// Whether `acknowledger` may end the open notice addressed to `recipients` that shows `subject`,
/// giving the digest `given` of what they were shown: [`AnswerRefusal::NotPermitted`] first, then
/// [`AnswerRefusal::StaleSubject`] when `given` is not the digest of `subject`.
pub fn acknowledgeable(
    acknowledger: &Acknowledger,
    recipients: &Recipients,
    given: &str,
    subject: &Value,
) -> Result<(), AnswerRefusal> {
    if !may_acknowledge(acknowledger, recipients) {
        return Err(AnswerRefusal::NotPermitted);
    }
    if given != subject_sha256(subject) {
        return Err(AnswerRefusal::StaleSubject);
    }
    Ok(())
}
