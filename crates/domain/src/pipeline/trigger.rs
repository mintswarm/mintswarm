//! Triggers: the `issue`, `comment` and `pr` forms, with `limit` and `concurrency`.
//!
//! Which keys may stand together beyond the forms (refusal, lifecycle and check events in one
//! `pr` trigger, `check` and `action` with check events, `label` with `labeled`, where `per: pr`
//! and `cancel_on` are legal) is the loader's question, not the parser's.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::FormError;
use super::call::{Chain, one_key};
use super::check::CheckName;
use super::scalar::Name;

/// A string that is never empty: an issue type, a label, a branch name or a glob.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NonEmptyString(String);

impl NonEmptyString {
    /// Parses a non-empty string.
    pub fn parse(text: &str) -> Result<NonEmptyString, FormError> {
        if text.is_empty() {
            return Err(FormError::new("non-empty string", text, "it is empty"));
        }
        Ok(NonEmptyString(text.to_owned()))
    }

    /// The string as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NonEmptyString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

string_form!(NonEmptyString, custom_schema);

impl JsonSchema for NonEmptyString {
    fn schema_name() -> Cow<'static, str> {
        "NonEmptyString".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "description": "A non-empty string.",
        })
    }
}

/// Reads a list that holds at least one entry, refusing `[]` as a `form`.
fn non_empty<'de, D, T>(deserializer: D, form: &'static str) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let items = Vec::<T>::deserialize(deserializer)?;
    if items.is_empty() {
        return Err(de::Error::custom(FormError::new(
            form,
            "[]",
            "the list holds at least one entry",
        )));
    }
    Ok(items)
}

/// A trigger: exactly one of `issue`, `comment` and `pr`, beside optional `limit` and
/// `concurrency`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "TriggerFields")]
pub struct Trigger {
    /// What the trigger matches.
    pub on: TriggerOn,
    /// The bound on the runs it admits per subject.
    pub limit: Option<Limit>,
    /// Who owns the subject while a run is admitted.
    pub concurrency: Option<Concurrency>,
}

/// The form of a trigger, told by its one subject key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerOn {
    /// `issue: { type, labels, trust }`.
    Issue(IssueTrigger),
    /// `comment: { issue | pr, kind, events, author }`.
    Comment(CommentTrigger),
    /// `pr: { events, head, source, base, label, sender }`.
    Pr(PrTrigger),
}

/// The keys a trigger may hold, before its form is told by them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TriggerFields {
    #[serde(default)]
    issue: Option<IssueTrigger>,
    #[serde(default)]
    comment: Option<CommentTrigger>,
    #[serde(default)]
    pr: Option<PrTrigger>,
    #[serde(default)]
    limit: Option<Limit>,
    #[serde(default)]
    concurrency: Option<Concurrency>,
}

impl TryFrom<TriggerFields> for Trigger {
    type Error = FormError;

    fn try_from(fields: TriggerFields) -> Result<Trigger, FormError> {
        let on = match (fields.issue, fields.comment, fields.pr) {
            (Some(issue), None, None) => TriggerOn::Issue(issue),
            (None, Some(comment), None) => TriggerOn::Comment(comment),
            (None, None, Some(pr)) => TriggerOn::Pr(pr),
            (issue, comment, pr) => {
                let keys: Vec<&str> = [
                    ("issue", issue.is_some()),
                    ("comment", comment.is_some()),
                    ("pr", pr.is_some()),
                ]
                .into_iter()
                .filter_map(|(key, present)| present.then_some(key))
                .collect();
                return Err(FormError::new(
                    "trigger",
                    keys.join(", "),
                    "a trigger holds exactly one of `issue`, `comment` and `pr`",
                ));
            }
        };
        Ok(Trigger {
            on,
            limit: fields.limit,
            concurrency: fields.concurrency,
        })
    }
}

/// Writes the trigger as a definition spells it: its one subject key, beside `limit` and
/// `concurrency` when given.
impl Serialize for Trigger {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match &self.on {
            TriggerOn::Issue(issue) => map.serialize_entry("issue", issue)?,
            TriggerOn::Comment(comment) => map.serialize_entry("comment", comment)?,
            TriggerOn::Pr(pr) => map.serialize_entry("pr", pr)?,
        }
        if let Some(limit) = &self.limit {
            map.serialize_entry("limit", limit)?;
        }
        if let Some(concurrency) = &self.concurrency {
            map.serialize_entry("concurrency", concurrency)?;
        }
        map.end()
    }
}

impl JsonSchema for Trigger {
    fn schema_name() -> Cow<'static, str> {
        "Trigger".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let limit = generator.subschema_for::<Limit>();
        let concurrency = generator.subschema_for::<Concurrency>();
        let issue = generator.subschema_for::<IssueTrigger>();
        let comment = generator.subschema_for::<CommentTrigger>();
        let pr = generator.subschema_for::<PrTrigger>();
        let form = |key: &str, subject: Schema| {
            json_schema!({
                "type": "object",
                "properties": {
                    key: subject,
                    "limit": limit.clone(),
                    "concurrency": concurrency.clone(),
                },
                "required": [key],
                "additionalProperties": false,
            })
        };
        json_schema!({
            "description": "A trigger: exactly one of `issue`, `comment` and `pr`, beside optional `limit` and `concurrency`.",
            "oneOf": [form("issue", issue), form("comment", comment), form("pr", pr)],
        })
    }
}

/// The trust an `issue` trigger requires, as intake trust decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    /// `trusted`.
    Trusted,
}

/// `issue: { type, labels, trust }`: matches an issue of the type, with all the labels.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueTrigger {
    /// The issue type, as the tracker's type source gives it.
    #[serde(rename = "type")]
    pub type_: NonEmptyString,
    /// The labels, all of which must be present; empty when absent.
    #[serde(default)]
    pub labels: Vec<NonEmptyString>,
    /// The trust intake must have decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<Trust>,
}

/// How one `issue` trigger stands against another under `pipelines.md` §6.8's precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Precedence {
    /// The two are on different issue types, so no item matches both.
    Unrelated,
    /// This trigger's label set strictly contains the other's, whatever their trust.
    Wins,
    /// The other trigger's label set strictly contains this one's, whatever their trust.
    Loses,
    /// The two have the same type, label set and trust.
    Equal,
    /// The two are on one type, and their label sets are neither nested nor equal, or are equal
    /// with a different trust.
    Ambiguous,
}

impl IssueTrigger {
    /// Its labels as a set, compared as written.
    fn label_set(&self) -> BTreeSet<&str> {
        self.labels.iter().map(NonEmptyString::as_str).collect()
    }

    /// Whether it matches an issue of `type_` carrying `labels`, whose intake trust is `trusted`.
    pub fn matches(&self, type_: &str, labels: &[&str], trusted: bool) -> bool {
        self.type_.as_str() == type_
            && self
                .labels
                .iter()
                .all(|label| labels.contains(&label.as_str()))
            && (self.trust.is_none() || trusted)
    }

    /// How it stands against `other`.
    pub fn precedence(&self, other: &IssueTrigger) -> Precedence {
        if self.type_ != other.type_ {
            return Precedence::Unrelated;
        }
        let (mine, theirs) = (self.label_set(), other.label_set());
        if mine == theirs {
            return if self.trust == other.trust {
                Precedence::Equal
            } else {
                Precedence::Ambiguous
            };
        }
        if mine.is_superset(&theirs) {
            Precedence::Wins
        } else if mine.is_subset(&theirs) {
            Precedence::Loses
        } else {
            Precedence::Ambiguous
        }
    }
}

/// The key of the trigger of `triggers` that an issue of `type_` carrying `labels`, of intake
/// trust `trusted`, selects: the matching trigger whose label set strictly contains every other
/// matching one's. `None` when none matches, or when no matching trigger wins over every other.
pub fn select_issue<'t, K>(
    triggers: impl IntoIterator<Item = (K, &'t IssueTrigger)>,
    type_: &str,
    labels: &[&str],
    trusted: bool,
) -> Option<K> {
    let matching: Vec<(K, &IssueTrigger)> = triggers
        .into_iter()
        .filter(|(_, trigger)| trigger.matches(type_, labels, trusted))
        .collect();
    let winner = matching.iter().position(|(_, trigger)| {
        matching.iter().all(|(_, other)| {
            std::ptr::eq(*trigger, *other) || trigger.precedence(other) == Precedence::Wins
        })
    })?;
    matching.into_iter().nth(winner).map(|(key, _)| key)
}

/// `comment: { issue | pr, kind, events, author }`: matches a comment on the subject.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "CommentFields")]
pub struct CommentTrigger {
    /// The subject commented on.
    pub subject: CommentSubject,
    /// The kind of comment.
    pub kind: CommentKind,
    /// The comment events; absent means `[created]`.
    pub events: Option<Vec<CommentEvent>>,
    /// Who may have written it.
    pub author: Authors,
}

/// A `comment` trigger's subject, told by its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentSubject {
    /// `issue: { type, labels }`.
    Issue(CommentIssue),
    /// `pr: { source, base, state, labels }`.
    Pr(CommentPr),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommentFields {
    #[serde(default)]
    issue: Option<CommentIssue>,
    #[serde(default)]
    pr: Option<CommentPr>,
    kind: CommentKind,
    #[serde(default)]
    events: Option<Vec<CommentEvent>>,
    author: Authors,
}

impl TryFrom<CommentFields> for CommentTrigger {
    type Error = FormError;

    fn try_from(fields: CommentFields) -> Result<CommentTrigger, FormError> {
        let subject = match (fields.issue, fields.pr) {
            (Some(issue), None) => CommentSubject::Issue(issue),
            (None, Some(pr)) => CommentSubject::Pr(pr),
            (Some(_), Some(_)) => {
                return Err(FormError::new(
                    "comment trigger",
                    "issue, pr",
                    "a comment trigger's subject is exactly one of `issue` and `pr`",
                ));
            }
            (None, None) => {
                return Err(FormError::new(
                    "comment trigger",
                    "{}",
                    "a comment trigger's subject is exactly one of `issue` and `pr`",
                ));
            }
        };
        Ok(CommentTrigger {
            subject,
            kind: fields.kind,
            events: fields.events,
            author: fields.author,
        })
    }
}

/// Writes the trigger as `{ issue | pr, kind, events, author }`, with `events` only when given.
impl Serialize for CommentTrigger {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match &self.subject {
            CommentSubject::Issue(issue) => map.serialize_entry("issue", issue)?,
            CommentSubject::Pr(pr) => map.serialize_entry("pr", pr)?,
        }
        map.serialize_entry("kind", &self.kind)?;
        if let Some(events) = &self.events {
            map.serialize_entry("events", events)?;
        }
        map.serialize_entry("author", &self.author)?;
        map.end()
    }
}

impl JsonSchema for CommentTrigger {
    fn schema_name() -> Cow<'static, str> {
        "CommentTrigger".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let kind = generator.subschema_for::<CommentKind>();
        let events = generator.subschema_for::<Vec<CommentEvent>>();
        let author = generator.subschema_for::<Authors>();
        let issue = generator.subschema_for::<CommentIssue>();
        let pr = generator.subschema_for::<CommentPr>();
        let form = |key: &str, subject: Schema| {
            json_schema!({
                "type": "object",
                "properties": {
                    key: subject,
                    "kind": kind.clone(),
                    "events": events.clone(),
                    "author": author.clone(),
                },
                "required": [key, "kind", "author"],
                "additionalProperties": false,
            })
        };
        json_schema!({
            "description": "A comment trigger: exactly one subject, `issue` or `pr`, with the comment's kind, events and author.",
            "oneOf": [form("issue", issue), form("pr", pr)],
        })
    }
}

/// A `comment` trigger's `issue` subject.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentIssue {
    /// The issue type.
    #[serde(rename = "type")]
    pub type_: NonEmptyString,
    /// The labels, all of which must be present; empty when absent.
    #[serde(default)]
    pub labels: Vec<NonEmptyString>,
}

/// Where a PR's head is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrSource {
    /// The head is in a fork.
    Fork,
    /// The head is in the repository itself.
    Repository,
}

/// A PR's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    /// `open`.
    Open,
    /// `closed`.
    Closed,
}

/// A `comment` trigger's `pr` subject.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentPr {
    /// Where the PR's head is; either when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PrSource>,
    /// The PR's target branch, a name or a glob; the work branch when absent.
    #[serde(default)]
    pub base: Option<NonEmptyString>,
    /// The PR's state.
    pub state: PrState,
    /// The labels, all of which must be present; empty when absent.
    #[serde(default)]
    pub labels: Vec<NonEmptyString>,
}

/// A comment event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommentEvent {
    /// `created`.
    Created,
    /// `edited`.
    Edited,
}

/// `comment.kind`: `review`, `any` or `{ command: <word> }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentKind {
    /// A comment the maintainer marks as a review.
    Review,
    /// Every comment.
    Any,
    /// A comment holding a line that is exactly `/<word>`.
    Command(Name),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandFields {
    command: Name,
}

impl<'de> Deserialize<'de> for CommentKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KindVisitor;

        impl<'de> Visitor<'de> for KindVisitor {
            type Value = CommentKind;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a comment kind: `review`, `any` or `{ command: <word> }`")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<CommentKind, E> {
                match value {
                    "review" => Ok(CommentKind::Review),
                    "any" => Ok(CommentKind::Any),
                    _ => Err(E::custom(FormError::new(
                        "comment kind",
                        value,
                        "a bare comment kind is `review` or `any`",
                    ))),
                }
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<CommentKind, A::Error> {
                let fields =
                    CommandFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(CommentKind::Command(fields.command))
            }
        }

        deserializer.deserialize_any(KindVisitor)
    }
}

/// Writes `review`, `any` or `{ command: <word> }`.
impl Serialize for CommentKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            CommentKind::Review => serializer.serialize_str("review"),
            CommentKind::Any => serializer.serialize_str("any"),
            CommentKind::Command(word) => one_key(serializer, "command", word),
        }
    }
}

impl JsonSchema for CommentKind {
    fn schema_name() -> Cow<'static, str> {
        "CommentKind".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<Name>();
        json_schema!({
            "description": "A comment kind: `review`, `any`, or `{ command: <word> }`.",
            "oneOf": [
                { "type": "string", "enum": ["review", "any"] },
                {
                    "type": "object",
                    "properties": { "command": name },
                    "required": ["command"],
                    "additionalProperties": false,
                },
            ],
        })
    }
}

/// One `comment.author` form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Author {
    /// `{ action: <tracker action> }`: an account allowed the `tracker.actions` entry.
    Action(Name),
    /// `any`: any account that is not a bot.
    Any,
    /// `pr_author`: the PR's author.
    PrAuthor,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionFields {
    action: Name,
}

struct AuthorVisitor;

impl<'de> Visitor<'de> for AuthorVisitor {
    type Value = Author;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a comment author: `any`, `pr_author` or `{ action: <tracker action> }`")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Author, E> {
        match value {
            "any" => Ok(Author::Any),
            "pr_author" => Ok(Author::PrAuthor),
            _ => Err(E::custom(FormError::new(
                "comment author",
                value,
                "a bare author is `any` or `pr_author`",
            ))),
        }
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Author, A::Error> {
        let fields = ActionFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
        Ok(Author::Action(fields.action))
    }
}

impl<'de> Deserialize<'de> for Author {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(AuthorVisitor)
    }
}

/// The schema of a one-key `{ action: <name> }` mapping.
fn action_form(name: Schema) -> Schema {
    json_schema!({
        "type": "object",
        "properties": { "action": name },
        "required": ["action"],
        "additionalProperties": false,
    })
}

/// Writes `any`, `pr_author` or `{ action: <tracker action> }`.
impl Serialize for Author {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Author::Action(action) => one_key(serializer, "action", action),
            Author::Any => serializer.serialize_str("any"),
            Author::PrAuthor => serializer.serialize_str("pr_author"),
        }
    }
}

impl JsonSchema for Author {
    fn schema_name() -> Cow<'static, str> {
        "Author".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<Name>();
        json_schema!({
            "description": "A comment author: `any`, `pr_author`, or `{ action: <tracker action> }`.",
            "oneOf": [{ "type": "string", "enum": ["any", "pr_author"] }, action_form(name)],
        })
    }
}

/// `comment.author`: one author form, or a list of them, any of which matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authors {
    /// One form.
    One(Author),
    /// A non-empty list of forms.
    Any(Vec<Author>),
}

impl<'de> Deserialize<'de> for Authors {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AuthorsVisitor;

        impl<'de> Visitor<'de> for AuthorsVisitor {
            type Value = Authors;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a comment author or a list of comment authors")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Authors, E> {
                AuthorVisitor.visit_str(value).map(Authors::One)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Authors, A::Error> {
                AuthorVisitor.visit_map(map).map(Authors::One)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Authors, A::Error> {
                non_empty(
                    de::value::SeqAccessDeserializer::new(seq),
                    "comment author list",
                )
                .map(Authors::Any)
            }
        }

        deserializer.deserialize_any(AuthorsVisitor)
    }
}

/// Writes one author form as itself and a list as a list.
impl Serialize for Authors {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Authors::One(author) => author.serialize(serializer),
            Authors::Any(authors) => authors.serialize(serializer),
        }
    }
}

impl JsonSchema for Authors {
    fn schema_name() -> Cow<'static, str> {
        "Authors".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let author = generator.subschema_for::<Author>();
        json_schema!({
            "description": "A comment author, or a list of comment authors any of which matches.",
            "oneOf": [author.clone(), { "type": "array", "items": author, "minItems": 1 }],
        })
    }
}

/// A `pr` trigger's event: a refusal event, a lifecycle event or a check event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrEvent {
    /// Refusal: required checks failed.
    ChecksFailed,
    /// Refusal: the PR conflicts with its base.
    Conflict,
    /// Refusal: a review requested changes.
    ChangesRequested,
    /// Lifecycle: the PR was opened.
    Opened,
    /// Lifecycle: the PR was reopened.
    Reopened,
    /// Lifecycle: the PR's head moved.
    Synchronize,
    /// Lifecycle: the PR's body was edited.
    Edited,
    /// Lifecycle: a label was added.
    Labeled,
    /// Check: a button of the named keeper check run was clicked (`check_run.requested_action`).
    RequestedAction,
    /// Check: GitHub's re-run link of the named keeper check run was used
    /// (`check_run.rerequested`).
    Rerequested,
}

/// The class of a [`PrEvent`]; one `pr` trigger takes events of one class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PrEventClass {
    /// `checks_failed`, `conflict` and `changes_requested`.
    Refusal,
    /// `opened`, `reopened`, `synchronize`, `edited` and `labeled`.
    Lifecycle,
    /// `requested_action` and `rerequested`.
    Check,
}

impl PrEventClass {
    /// The class as `pipelines.md` names it.
    pub fn as_str(self) -> &'static str {
        match self {
            PrEventClass::Refusal => "refusal",
            PrEventClass::Lifecycle => "lifecycle",
            PrEventClass::Check => "check",
        }
    }
}

impl fmt::Display for PrEventClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PrEvent {
    /// The event's class.
    pub fn class(self) -> PrEventClass {
        match self {
            PrEvent::ChecksFailed | PrEvent::Conflict | PrEvent::ChangesRequested => {
                PrEventClass::Refusal
            }
            PrEvent::Opened
            | PrEvent::Reopened
            | PrEvent::Synchronize
            | PrEvent::Edited
            | PrEvent::Labeled => PrEventClass::Lifecycle,
            PrEvent::RequestedAction | PrEvent::Rerequested => PrEventClass::Check,
        }
    }
}

/// A `pr.action` value: the identifier of the keeper check run's button a `requested_action`
/// event clicked. Only `rerun` may start a pipeline; `continue` and `accept` answer the review
/// cap's human call, and the loader refuses them here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckAction {
    /// `rerun`: run the check's pipeline again.
    Rerun,
    /// `continue`: grant the capped review loop more rounds.
    Continue,
    /// `accept`: accept the capped review as it stands.
    Accept,
}

impl CheckAction {
    /// The identifier as written.
    pub fn as_str(self) -> &'static str {
        match self {
            CheckAction::Rerun => "rerun",
            CheckAction::Continue => "continue",
            CheckAction::Accept => "accept",
        }
    }
}

/// A `pr.sender` entry: who may have added the label, or, with check events, clicked the button
/// or the re-run link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sender {
    /// `keeper`: the factory's keeper App.
    Keeper,
    /// `{ action: <tracker action> }`: an account allowed the `tracker.actions` entry.
    Action(Name),
}

impl<'de> Deserialize<'de> for Sender {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SenderVisitor;

        impl<'de> Visitor<'de> for SenderVisitor {
            type Value = Sender;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a sender: `keeper` or `{ action: <tracker action> }`")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Sender, E> {
                if value == "keeper" {
                    Ok(Sender::Keeper)
                } else {
                    Err(E::custom(FormError::new(
                        "sender",
                        value,
                        "a bare sender is `keeper`",
                    )))
                }
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Sender, A::Error> {
                let fields = ActionFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(Sender::Action(fields.action))
            }
        }

        deserializer.deserialize_any(SenderVisitor)
    }
}

/// Writes `keeper` or `{ action: <tracker action> }`.
impl Serialize for Sender {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Sender::Keeper => serializer.serialize_str("keeper"),
            Sender::Action(action) => one_key(serializer, "action", action),
        }
    }
}

impl JsonSchema for Sender {
    fn schema_name() -> Cow<'static, str> {
        "Sender".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<Name>();
        json_schema!({
            "description": "A sender: `keeper`, or `{ action: <tracker action> }`.",
            "oneOf": [{ "type": "string", "enum": ["keeper"] }, action_form(name)],
        })
    }
}

fn pr_events<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PrEvent>, D::Error> {
    non_empty(deserializer, "pr event list")
}

/// `pr: { events, head, source, base, label, check, action, sender }`: matches an event on a PR,
/// or, with check events, on the PR's keeper check run named `check`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrTrigger {
    /// The events it matches, never empty.
    #[serde(deserialize_with = "pr_events")]
    #[schemars(length(min = 1))]
    pub events: Vec<PrEvent>,
    /// A glob the PR's head branch matches; any head when absent.
    #[serde(default)]
    pub head: Option<NonEmptyString>,
    /// Where the PR's head is; either when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PrSource>,
    /// The PR's target branch, a name or a glob; the work branch when absent.
    #[serde(default)]
    pub base: Option<NonEmptyString>,
    /// The label a `labeled` event added.
    #[serde(default)]
    pub label: Option<NonEmptyString>,
    /// The keeper check run whose check events it matches; with check events only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckName>,
    /// The button a `requested_action` event clicked; with `requested_action` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<CheckAction>,
    /// Who may have added the label, or clicked the check run's button or re-run link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<Vec<Sender>>,
}

/// What a `limit` counts per.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimitPer {
    /// Per PR.
    Pr,
}

fn at_least_one<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let max = u32::deserialize(deserializer)?;
    if max == 0 {
        return Err(de::Error::custom(FormError::new(
            "limit",
            "0",
            "`max` is at least 1",
        )));
    }
    Ok(max)
}

/// `limit: { per, group, max, exceeded }`: the bound on the runs admitted per subject, counted
/// across the pipelines sharing the group.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    /// What it counts per.
    pub per: LimitPer,
    /// The group whose pipelines share the count.
    pub group: Name,
    /// The number of runs admitted.
    #[serde(deserialize_with = "at_least_one")]
    #[schemars(range(min = 1))]
    pub max: u32,
    /// The chain run instead of a run once the limit is reached.
    pub exceeded: Chain,
}

/// What `concurrency` scopes ownership to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConcurrencyPer {
    /// The work item, the issue that opened the PR.
    WorkItem,
    /// The PR.
    Pr,
}

/// An event that abandons a group's runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CancelOn {
    /// The PR's head moved past a run's head.
    HeadMoved,
    /// The PR closed.
    Closed,
}

/// `concurrency: { per, group, cancel_on }`: who owns the subject while a run is admitted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Concurrency {
    /// What ownership is scoped to.
    pub per: ConcurrencyPer,
    /// The group whose runs share ownership; the subject's default group when absent.
    #[serde(default)]
    pub group: Option<Name>,
    /// The events that abandon the group's runs; empty when absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancel_on: Vec<CancelOn>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn issue(type_: &str, labels: &[&str], trusted: bool) -> IssueTrigger {
        let mut value = json!({ "type": type_, "labels": labels });
        if trusted {
            value["trust"] = json!("trusted");
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn each_precedence_arm() {
        let a = issue("Task", &["a"], false);
        let ab = issue("Task", &["a", "b"], false);
        let ac = issue("Task", &["a", "c"], false);
        assert_eq!(
            a.precedence(&issue("Bug", &["a"], false)),
            Precedence::Unrelated
        );
        assert_eq!(ab.precedence(&a), Precedence::Wins);
        assert_eq!(a.precedence(&ab), Precedence::Loses);
        assert_eq!(ab.precedence(&ac), Precedence::Ambiguous);
        assert_eq!(
            ab.precedence(&issue("Task", &["b", "a", "a"], false)),
            Precedence::Equal
        );
        assert_eq!(
            a.precedence(&issue("Task", &["a"], true)),
            Precedence::Ambiguous
        );
        assert_eq!(
            issue("Task", &["a", "b"], true).precedence(&a),
            Precedence::Wins,
            "the containing label set wins whatever the trust"
        );
        assert_eq!(
            a.precedence(&issue("Task", &["A"], false)),
            Precedence::Ambiguous,
            "labels compare as written"
        );
    }

    #[test]
    fn matches_reads_type_labels_and_trust() {
        let trusted = issue("Task", &["a"], true);
        assert!(trusted.matches("Task", &["a", "b"], true));
        assert!(!trusted.matches("Task", &["a", "b"], false));
        assert!(!trusted.matches("Bug", &["a"], true));
        assert!(!trusted.matches("Task", &["b"], true));
        assert!(issue("Task", &[], false).matches("Task", &[], false));
    }

    #[test]
    fn select_issue_takes_the_containing_label_set() {
        let a = issue("Task", &["a"], false);
        let ab = issue("Task", &["a", "b"], false);
        let ac = issue("Task", &["a", "c"], false);
        let both = [("first", &a), ("second", &ab)];
        assert_eq!(
            select_issue(both, "Task", &["a", "b"], false),
            Some("second")
        );
        assert_eq!(select_issue(both, "Task", &["a"], false), Some("first"));
        assert_eq!(select_issue(both, "Task", &["b"], false), None);
        let clash = [("ab", &ab), ("ac", &ac)];
        assert_eq!(select_issue(clash, "Task", &["a", "b", "c"], false), None);
        assert_eq!(select_issue(clash, "Task", &["a", "c"], false), Some("ac"));
    }
}
