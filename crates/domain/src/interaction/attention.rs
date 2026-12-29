//! What the Control API's attention reads serve, as pure rules over what the caller read: the
//! subject an entry shows and its digest, the group an entry and its row belong to, the order of
//! the rows, the reason and head of an escalation on a pull request, and the default view.
//!
//! - **The served subject** ([`served_subject`]) is the record's subject, joined for a review
//!   request by `pull: {repository, number, head}`, the pull request and its current head, and for
//!   an escalation on a pull request by `pull: {repository, number}`. Every other kind serves its
//!   subject as stored. [`served_sha256`] is the subject digest of the served subject, so a review
//!   request's changes when the head moves and an escalation's does not.
//! - **Groups** ([`entry_group`]): blocking entries first (question sets, human calls,
//!   escalations, permission requests, `cancelled` ones and approvals), then review requests,
//!   then assumptions, then notices. A row's group is that of its first entry in this order.
//! - **Rows** sort by [`RowOrder`]: group, then the oldest entry's opening, then the row key.
//! - **The default view** ([`Viewer`]): an unidentified caller sees every row. A person sees an
//!   item they own or nobody owns, one with an open question set or assumption, or one with an
//!   entry of another kind that assigns them; a review request asked of them or a team of theirs;
//!   a notice with no recipients, or addressed to them or to a team of theirs, a team whose
//!   members could not be read counting as theirs; and an escalation on a pull request that
//!   assigns them or nobody. Logins and teams compare without case.

use std::time::SystemTime;

use serde_json::{Map, Value, json};

use super::notice::Recipients;
use super::outcome::subject_sha256;
use crate::item_dag::review_request::Reviewer;

/// What an attention entry is, as its group and the default view read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// A question set's `answer` interaction.
    QuestionSet,
    /// One call of a human action.
    HumanCall,
    /// An escalation of a work item's job.
    Escalation,
    /// An escalation on a pull request without a work item.
    PullEscalation,
    /// A stage's permission request.
    Permission,
    /// A cancelled job waiting for a person's decision.
    Cancelled,
    /// A design, decomposition, plan or pull request approval, or external steps.
    Approval,
    /// A review requested of a person or team on a pull request.
    ReviewRequest,
    /// An assumption a stage went ahead on.
    Assumption,
    /// A notice.
    Notice,
}

/// The group of an entry, and of its row: blocking first, notices last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// Entries that hold a run or an item until a person answers.
    Blocking,
    /// Review requests.
    ReviewRequest,
    /// Assumptions, which a person may overrule.
    Assumption,
    /// Notices, which ask no decision.
    Notice,
}

/// The group an entry of `kind` belongs to.
pub const fn entry_group(kind: EntryKind) -> Group {
    match kind {
        EntryKind::QuestionSet
        | EntryKind::HumanCall
        | EntryKind::Escalation
        | EntryKind::PullEscalation
        | EntryKind::Permission
        | EntryKind::Cancelled
        | EntryKind::Approval => Group::Blocking,
        EntryKind::ReviewRequest => Group::ReviewRequest,
        EntryKind::Assumption => Group::Assumption,
        EntryKind::Notice => Group::Notice,
    }
}

/// Where a row sorts: by group, then its oldest entry's opening, then its key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RowOrder {
    /// The row's group.
    pub group: Group,
    /// When its oldest entry opened.
    pub oldest: SystemTime,
    /// The row's key.
    pub key: String,
}

/// The order of the row `key` whose entries are of `kinds` and opened at `opened`; `None` for a
/// row with no entry.
pub fn row_order(
    key: &str,
    entries: impl IntoIterator<Item = (EntryKind, SystemTime)>,
) -> Option<RowOrder> {
    let mut order: Option<(Group, SystemTime)> = None;
    for (kind, opened) in entries {
        let group = entry_group(kind);
        order = Some(match order {
            None => (group, opened),
            Some((best, oldest)) => (best.min(group), oldest.min(opened)),
        });
    }
    order.map(|(group, oldest)| RowOrder {
        group,
        oldest,
        key: key.to_owned(),
    })
}

/// What a served subject is joined by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joined<'a> {
    /// Nothing: the subject as stored.
    Nothing,
    /// A review request's pull request and its current head, `None` while no pull row is known.
    PullHead {
        /// The repository, `owner/name`.
        repository: &'a str,
        /// The pull request's number.
        number: u64,
        /// Its current head commit.
        head: Option<&'a str>,
    },
    /// An escalation's pull request, without its head.
    Pull {
        /// The repository, `owner/name`.
        repository: &'a str,
        /// The pull request's number.
        number: u64,
    },
}

/// The subject an entry with the stored `subject` serves, joined by `joined` under the key
/// `pull`. A stored subject that is not an object is kept under `subject` beside it.
pub fn served_subject(subject: &Value, joined: Joined<'_>) -> Value {
    let pull = match joined {
        Joined::Nothing => return subject.clone(),
        Joined::PullHead {
            repository,
            number,
            head,
        } => json!({ "repository": repository, "number": number, "head": head }),
        Joined::Pull { repository, number } => {
            json!({ "repository": repository, "number": number })
        }
    };
    let mut object = match subject {
        Value::Object(object) => object.clone(),
        other => {
            let mut object = Map::new();
            object.insert("subject".to_owned(), other.clone());
            object
        }
    };
    object.insert("pull".to_owned(), pull);
    Value::Object(object)
}

/// The subject digest of the subject an entry serves: [`subject_sha256`] of
/// [`served_subject`].
pub fn served_sha256(subject: &Value, joined: Joined<'_>) -> String {
    subject_sha256(&served_subject(subject, joined))
}

/// What an escalation on a pull request says: why it was raised and, when it is keyed, the
/// head it was raised for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullEscalation {
    /// Why.
    pub reason: String,
    /// The head commit it was raised for, when keyed.
    pub head: Option<String>,
}

/// The escalation a pull request escalation's `subject`, `{"reason": …, "head": …}` with `head`
/// only when keyed, holds; `None` for a subject without a text `reason` or with a `head` that is
/// not text.
pub fn pull_escalation(subject: &Value) -> Option<PullEscalation> {
    let reason = subject.get("reason")?.as_str()?.to_owned();
    let head = match subject.get("head") {
        None | Some(Value::Null) => None,
        Some(head) => Some(head.as_str()?.to_owned()),
    };
    Some(PullEscalation { reason, head })
}

/// Who asks for the default view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Viewer {
    /// A caller the control plane cannot identify, who sees every row.
    Unidentified,
    /// A person.
    Person {
        /// Their tracker login.
        login: String,
        /// The teams they belong to, each `<owner>/<slug>`.
        teams: Vec<String>,
        /// The teams whose members could not be read, each `<owner>/<slug>`.
        unread: Vec<String>,
    },
}

impl Viewer {
    /// The person `login` in `teams`, with no team left unread.
    pub fn person(login: impl Into<String>, teams: Vec<String>) -> Self {
        Self::Person {
            login: login.into(),
            teams,
            unread: Vec::new(),
        }
    }

    /// Whether `logins` names the viewer, compared without case; false for an unidentified one.
    fn named_in(&self, logins: &[String]) -> bool {
        match self {
            Self::Unidentified => false,
            Self::Person { login, .. } => logins.iter().any(|named| same(named, login)),
        }
    }
}

/// Whether `a` and `b` are the same login or team, compared without case.
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The slugs of the teams of `owner` among `teams`, each `<owner>/<slug>`.
fn slugs_of(owner: &str, teams: &[String]) -> Vec<String> {
    teams
        .iter()
        .filter_map(|team| {
            let (of, slug) = team.split_once('/')?;
            same(of, owner).then(|| slug.to_owned())
        })
        .collect()
}

/// One entry of an item row, as the default view reads it.
#[derive(Clone, Copy, Debug)]
pub struct ItemEntry<'a> {
    /// Its kind.
    pub kind: EntryKind,
    /// The logins its record assigns.
    pub assigned: &'a [String],
}

/// Whether an item row with `entries`, whose item `owner` owns (`None` for nobody), is in
/// `viewer`'s default view.
pub fn item_in_view(viewer: &Viewer, owner: Option<&str>, entries: &[ItemEntry<'_>]) -> bool {
    let Viewer::Person { login, .. } = viewer else {
        return true;
    };
    owner.is_none_or(|owner| same(owner, login))
        || entries.iter().any(|entry| match entry.kind {
            EntryKind::QuestionSet | EntryKind::Assumption => true,
            _ => viewer.named_in(entry.assigned),
        })
}

/// Whether a review request asked of `reviewer` is in `viewer`'s default view: when it is asked
/// of them or of a team of theirs. A team whose members could not be read is not theirs here.
pub fn review_request_in_view(viewer: &Viewer, reviewer: &Reviewer) -> bool {
    match (viewer, reviewer) {
        (Viewer::Unidentified, _) => true,
        (Viewer::Person { login, .. }, Reviewer::Person(name)) => same(name, login),
        (Viewer::Person { teams, .. }, Reviewer::Team(name)) => {
            teams.iter().any(|team| same(team, name))
        }
    }
}

/// Whether a notice addressed to `recipients`, whose teams are teams of `owner`, is in
/// `viewer`'s default view: when it has no recipients, names them, or names a team of theirs or a
/// team whose members could not be read.
pub fn notice_in_view(viewer: &Viewer, recipients: &Recipients, owner: &str) -> bool {
    match viewer {
        Viewer::Unidentified => true,
        Viewer::Person {
            login,
            teams,
            unread,
        } => {
            recipients.is_empty()
                || recipients.names_login(login)
                || recipients.names_a_team_of(&slugs_of(owner, teams))
                || recipients.names_a_team_of(&slugs_of(owner, unread))
        }
    }
}

/// Whether an escalation on a pull request that assigns `assigned` is in `viewer`'s default
/// view: when it assigns them or nobody.
pub fn pull_escalation_in_view(viewer: &Viewer, assigned: &[String]) -> bool {
    matches!(viewer, Viewer::Unidentified) || assigned.is_empty() || viewer.named_in(assigned)
}
