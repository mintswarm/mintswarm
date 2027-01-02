//! The tracker and code host abstractions, design §9.
//!
//! The types hold the fields the pipeline reads; implementations may extend them.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cla::PrCommit;
use crate::field::{FieldChange, FieldError, FieldRead, FieldRef};
use crate::hosting::CodeOwnersFile;
use crate::ids::{IssueNumber, PrNumber, RevId, TrackerKey};
use crate::source_ref::{Neutralised, Surface};
use crate::vcs::BranchName;

/// A login on the tracker or code host.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Login(pub String);

/// The kind of an issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueType {
    Design,
    Plan,
    Implementation,
}

/// Where an issue's kind is read, from `tracker.kinds`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindSource {
    /// GitHub's issue type, by its name.
    IssueTypes,
    /// A label.
    Labels,
}

/// How an issue's GitHub type or labels map to its kind, built from `tracker.kinds`.
///
/// It also holds the optional goal, idea and decision names, the type's or label's name of a
/// project's goals, ideas and decisions. They are not work kinds: [`Kinds::resolve`] and
/// [`Kinds::name_of`] never consult them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kinds {
    source: KindSource,
    names: Vec<(IssueType, String)>,
    goal: Option<String>,
    idea: Option<String>,
    decision: Option<String>,
}

impl Kinds {
    /// Kinds read from GitHub's issue type, each kind with its type's name.
    pub fn issue_types(names: impl IntoIterator<Item = (IssueType, String)>) -> Self {
        Self {
            source: KindSource::IssueTypes,
            names: names.into_iter().collect(),
            goal: None,
            idea: None,
            decision: None,
        }
    }

    /// Kinds read from labels, each kind with its label.
    pub fn labels(names: impl IntoIterator<Item = (IssueType, String)>) -> Self {
        Self {
            source: KindSource::Labels,
            names: names.into_iter().collect(),
            goal: None,
            idea: None,
            decision: None,
        }
    }

    /// These kinds with `name` as the goal's type or label name.
    pub fn with_goal(mut self, name: String) -> Self {
        self.goal = Some(name);
        self
    }

    /// These kinds with `name` as the idea's type or label name.
    pub fn with_idea(mut self, name: String) -> Self {
        self.idea = Some(name);
        self
    }

    /// These kinds with `name` as the decision's type or label name.
    pub fn with_decision(mut self, name: String) -> Self {
        self.decision = Some(name);
        self
    }

    /// The goal's type or label name, `None` when the project names no goal.
    pub fn goal(&self) -> Option<&str> {
        self.goal.as_deref()
    }

    /// The idea's type or label name, `None` when the project names no idea.
    pub fn idea(&self) -> Option<&str> {
        self.idea.as_deref()
    }

    /// The decision's type or label name, `None` when the project names no decision.
    pub fn decision(&self) -> Option<&str> {
        self.decision.as_deref()
    }

    /// Where the kind is read.
    pub fn source(&self) -> KindSource {
        self.source
    }

    fn kind_of(&self, name: &str) -> Option<IssueType> {
        self.names
            .iter()
            .find(|(_, known)| known.eq_ignore_ascii_case(name))
            .map(|(kind, _)| *kind)
    }

    /// The type's or label's name that `kind` maps to, `None` when the mapping names none.
    pub fn name_of(&self, kind: IssueType) -> Option<&str> {
        self.names
            .iter()
            .find(|(known, _)| *known == kind)
            .map(|(_, name)| name.as_str())
    }

    /// The kind of an issue with GitHub type `type_name` and `labels`: the type's in issue-types
    /// mode, the first matching label's in labels mode, and `None` without a match.
    pub fn resolve(&self, type_name: Option<&str>, labels: &[String]) -> Option<IssueType> {
        match self.source {
            KindSource::IssueTypes => type_name.and_then(|name| self.kind_of(name)),
            KindSource::Labels => labels.iter().find_map(|label| self.kind_of(label)),
        }
    }
}

/// A login's role on a repository, as GitHub's collaborator permission read names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoRole {
    Admin,
    Maintain,
    Write,
    Triage,
    Read,
    /// Not a collaborator, or no such login.
    NoAccess,
}

/// Whether a tracker user is a bot: its user type is `Bot`, or its login ends in `[bot]` in any
/// ASCII case. `user_type` is the type the tracker reports, when the read gives one.
pub fn is_bot(login: &str, user_type: Option<&str>) -> bool {
    const SUFFIX: &str = "[bot]";
    user_type == Some("Bot")
        || (login.len() >= SUFFIX.len()
            && login.is_char_boundary(login.len() - SUFFIX.len())
            && login[login.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX))
}

impl RepoRole {
    /// Whether the role may push to the repository: admin, maintain and write.
    pub fn can_write(self) -> bool {
        matches!(self, Self::Admin | Self::Maintain | Self::Write)
    }

    /// Whether the role is `min` or above, in the order admin, maintain, write, triage, read
    /// and no access.
    pub fn at_least(self, min: Self) -> bool {
        self.rank() >= min.rank()
    }

    /// The role's rank, higher for more access.
    fn rank(self) -> u8 {
        match self {
            Self::Admin => 5,
            Self::Maintain => 4,
            Self::Write => 3,
            Self::Triage => 2,
            Self::Read => 1,
            Self::NoAccess => 0,
        }
    }
}

/// A login an issue is assigned to, with whether it is a bot as [`is_bot`] decides.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Assignee {
    pub login: Login,
    pub bot: bool,
}

/// An issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub number: IssueNumber,
    pub title: String,
    pub body: String,
    pub state: String,
    /// Why the issue is in its state, as the tracker gives it: on GitHub `completed`,
    /// `not_planned`, `duplicate` or `reopened`; `None` when it gives none.
    #[serde(default)]
    pub state_reason: Option<String>,
    pub labels: Vec<String>,
    pub issue_type: Option<IssueType>,
    /// The tracker's type name as read, whether `tracker.kinds` maps it or not; `None` when
    /// the issue has no type.
    #[serde(default)]
    pub type_name: Option<String>,
    pub author: Login,
    /// Whether the author is a bot, as [`is_bot`] decides from the author's login and type.
    #[serde(default)]
    pub author_is_bot: bool,
    pub url: String,
    /// The total from the issue's sub-issue summary.
    pub sub_issues: u64,
    /// The total from the issue's dependency summary: the issues that block it.
    pub blocked_by: u64,
    /// The logins the issue is assigned to, sorted by login, each once.
    #[serde(default)]
    pub assignees: Vec<Assignee>,
    /// When the tracker last updated the issue, RFC 3339; `None` when the read gave none.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// When the issue was closed, RFC 3339; `None` while it is open or was reopened.
    #[serde(default)]
    pub closed_at: Option<String>,
}

/// The [`Issue::state_reason`] of an issue closed as not planned.
pub const NOT_PLANNED: &str = "not_planned";

/// The [`Issue::state_reason`] of an issue closed as a duplicate.
pub const DUPLICATE: &str = "duplicate";

impl Issue {
    /// Whether the issue is closed without its work done: closed, with the reason
    /// [`NOT_PLANNED`] or [`DUPLICATE`].
    pub fn closed_without_completion(&self) -> bool {
        !self.state.eq_ignore_ascii_case("open")
            && self.state_reason.as_deref().is_some_and(|reason| {
                reason.eq_ignore_ascii_case(NOT_PLANNED) || reason.eq_ignore_ascii_case(DUPLICATE)
            })
    }
}

/// A comment on an issue or PR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    pub author: Login,
    /// Whether the author is a bot, as [`is_bot`] decides from the author's login and type.
    #[serde(default)]
    pub author_is_bot: bool,
    pub body: String,
    /// RFC 3339.
    pub created_at: String,
    /// RFC 3339.
    pub updated_at: String,
    pub url: String,
}

/// Where a read of an issue's comments left off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(pub String);

/// An issue and its comments since a cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRead {
    pub issue: Issue,
    pub comments: Vec<Comment>,
    pub cursor: Cursor,
    /// When the issue was created, as the tracker stamps it (`YYYY-MM-DDTHH:MM:SSZ` on GitHub);
    /// `None` when the read gives none.
    #[serde(default)]
    pub created_at: Option<String>,
}

/// What a comment is to the pipeline, design §9 "Reads and writes": a steer relays the
/// maintainer's direction, a note is the bot's own record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentMark {
    /// A trusted author's comment, or a bot comment carrying the steer marker.
    Steer,
    /// A bot comment carrying the note marker.
    Note,
}

/// A document published on an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub name: String,
    pub body: String,
}

/// An issue's artifact as its list shows it, without the body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSummary {
    /// The tracker's id of the artifact.
    pub id: u64,
    /// The artifact's number on its issue (1, 2, …), by which it is read.
    pub number: u64,
    pub name: String,
    /// Where people read it.
    pub url: String,
}

/// Why people are assigned to an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentReason {
    Plan,
    NeedsInput,
    Pr,
    ExternalSteps,
    Design,
    Decomposition,
    Escalation,
    Merge,
}

/// A child issue to file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubItem {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub issue_type: Option<IssueType>,
}

/// Who set a label on an item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelSetter {
    /// The account, as the tracker's other reads name it: on GitHub a bot's login ends in
    /// `[bot]`.
    pub login: Login,
    /// Whether the account is a bot.
    pub bot: bool,
}

/// One event that added a label to an item or removed one from it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelChange {
    /// The label's name; `None` when the tracker does not name it, so the event may be about any
    /// label.
    pub label: Option<String>,
    /// Whether the event added the label; meaningless while it is not named.
    pub added: bool,
    /// Who made the change; `None` when the tracker names no one, such as a deleted account.
    pub actor: Option<LabelSetter>,
}

/// The change that decides who set `label`, from an item's `newest_first` label changes: the
/// newest one about it, or the newest one that names no label when that is newer still, since it
/// may be about it. `None` when the changes hold neither. Names are compared ASCII
/// case-insensitively.
pub fn deciding_change<'a>(
    label: &str,
    newest_first: impl IntoIterator<Item = &'a LabelChange>,
) -> Option<&'a LabelChange> {
    newest_first.into_iter().find(|change| {
        change
            .label
            .as_deref()
            .is_none_or(|name| name.eq_ignore_ascii_case(label))
    })
}

/// What a read says of who set a label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetBy {
    /// This account set it.
    Known(LabelSetter),
    /// The tracker does not say.
    Unknown,
}

impl SetBy {
    /// Who set a label whose [`deciding_change`] is `change`: the actor of a change that added
    /// the label, and unknown for a removal, an unnamed label, no actor and no change at all.
    pub fn of(change: Option<&LabelChange>) -> Self {
        change
            .filter(|change| change.label.is_some() && change.added)
            .and_then(|change| change.actor.clone())
            .map_or(Self::Unknown, Self::Known)
    }
}

/// Who set each of an item's labels, as far as it was read. A label that is absent was not read,
/// which is not the same as one whose setter is [`SetBy::Unknown`]. Labels are compared ASCII
/// case-insensitively.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelSetters(BTreeMap<String, SetBy>);

impl LabelSetters {
    /// What was read of `label`; `None` when it was not read.
    pub fn get(&self, label: &str) -> Option<&SetBy> {
        self.0.get(&label.to_ascii_lowercase())
    }

    /// Records what was read of `label`, unless it is recorded already.
    pub fn insert(&mut self, label: &str, set_by: SetBy) {
        self.0.entry(label.to_ascii_lowercase()).or_insert(set_by);
    }

    /// Adds the labels of `other` that are not read here; a label read in both keeps its answer.
    pub fn merge(&mut self, other: Self) {
        for (label, set_by) in other.0 {
            self.0.entry(label).or_insert(set_by);
        }
    }
}

/// How an issue relates to another item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Parent,
    SubItem,
    PullRequest,
}

/// A link from an issue to another item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub kind: LinkKind,
    pub number: u64,
}

/// An issue's parent issue as [`Collaborators::read_parent`] reads it: its number and its
/// author.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentIssue {
    pub number: IssueNumber,
    /// The parent's author; `None` when the read named no user login, so the parent's author
    /// is no person.
    pub author: Option<Login>,
    /// Whether the author is a bot, as [`is_bot`] decides; false when there is no author.
    pub author_is_bot: bool,
}

/// Which way a dependency points from an issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The issues that block this one.
    BlockedBy,
    /// The issues this one blocks.
    Blocking,
}

/// An issue on the other end of a dependency.
///
/// A dependency is read only through [`Links::read_dependencies`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    /// The issue's repository, in `owner/name` form.
    pub repository: String,
    pub number: IssueNumber,
    /// Whether the issue is still open.
    pub open: bool,
}

/// The state [`Issues::set_issue_state`] puts an issue in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueState {
    /// Open, or reopened when it was closed.
    Open,
    /// Closed, for the reason given.
    Closed(CloseReason),
}

/// Why an issue is closed, as [`IssueState::Closed`] gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// Its work is done.
    Completed,
    /// It will not be done: the tracker's [`NOT_PLANNED`].
    NotPlanned,
    /// Another issue holds it: the tracker's [`DUPLICATE`].
    Duplicate,
}

/// A sub-issue of an issue, as [`Links::read_sub_issues`] reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubIssue {
    /// The sub-issue's repository, in `owner/name` form.
    pub repository: String,
    pub number: IssueNumber,
    /// Whether the sub-issue is still open.
    pub open: bool,
    /// Why the sub-issue is in its state, as [`Issue::state_reason`] holds it.
    pub state_reason: Option<String>,
}

impl SubIssue {
    /// Whether the sub-issue is closed with its work done: closed, and not as [`NOT_PLANNED`]
    /// or [`DUPLICATE`], as [`Issue::closed_without_completion`] reads a closed issue.
    pub fn completed(&self) -> bool {
        !self.open
            && !self.state_reason.as_deref().is_some_and(|reason| {
                reason.eq_ignore_ascii_case(NOT_PLANNED) || reason.eq_ignore_ascii_case(DUPLICATE)
            })
    }
}

/// The error every tracker capability but [`Fields`] shares, so a [`Tracker`] has one error.
pub trait TrackerBase: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;
}

/// Reading, filing and typing issues.
pub trait Issues: TrackerBase {
    /// Issues ready to be picked up.
    fn fetch_ready(&self) -> impl Future<Output = Result<Vec<Issue>, Self::Error>> + Send;

    /// An issue and its comments since a cursor.
    fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> impl Future<Output = Result<IssueRead, Self::Error>> + Send;

    /// Files `item` as a new issue with its type and labels, checks the tracker holds both, and
    /// links it as a sub-issue of `parent`; returns the issue as filed. A type or labels the
    /// tracker did not take fail the call after the issue was created, before the link.
    fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> impl Future<Output = Result<Issue, Self::Error>> + Send;

    fn set_issue_type(
        &self,
        issue: IssueNumber,
        kind: IssueType,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Puts `issue` in `state`: closes it for the reason given, or reopens it. An issue already
    /// in that state succeeds.
    fn set_issue_state(
        &self,
        issue: IssueNumber,
        state: IssueState,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// An issue's links to other issues and its dependencies.
pub trait Links: TrackerBase {
    fn read_links(
        &self,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Vec<Link>, Self::Error>> + Send;

    /// Link the existing issue `child` as a sub-issue of `parent`, never moving a child that has
    /// another parent; a link that is already there succeeds.
    fn link_sub_item(
        &self,
        parent: IssueNumber,
        child: IssueNumber,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Record that `issue` is blocked by `blocker`; a dependency that is already there succeeds.
    fn link_dependency(
        &self,
        issue: IssueNumber,
        blocker: IssueNumber,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// The issues that block `issue`, or that it blocks.
    fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> impl Future<Output = Result<Vec<Dependency>, Self::Error>> + Send;

    /// The sub-issues of `issue`, open and closed, each with its state.
    fn read_sub_issues(
        &self,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Vec<SubIssue>, Self::Error>> + Send;
}

/// Linking pull requests to issues.
pub trait PullLinks: TrackerBase {
    fn link_pr(
        &self,
        issue: IssueNumber,
        pr: PrNumber,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// An issue's status.
pub trait Statuses: TrackerBase {
    /// The issue's status; `None` when it has none.
    fn read_status(
        &self,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Option<String>, Self::Error>> + Send;

    fn set_status(
        &self,
        issue: IssueNumber,
        status: String,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Commenting on issues.
pub trait Comments: TrackerBase {
    fn post_comment(
        &self,
        issue: IssueNumber,
        body: String,
    ) -> impl Future<Output = Result<Comment, Self::Error>> + Send;
}

/// Publishing documents on issues.
pub trait Artifacts: TrackerBase {
    /// Publish a document on an issue; returns its URL.
    fn publish_artifact(
        &self,
        issue: IssueNumber,
        artifact: Artifact,
    ) -> impl Future<Output = Result<String, Self::Error>> + Send;
}

/// Assigning people to items.
pub trait Assignments: TrackerBase {
    /// Assign people to an item while it waits on them.
    fn assign(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
        reason: AssignmentReason,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Release the assignments of an item that one of the tracker's own logins, or its App,
    /// made, keeping those a person made.
    fn release(&self, issue: IssueNumber) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// The people [`Assignments::release`] would remove from an item now; it only reads.
    fn own_assignees(
        &self,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Vec<Login>, Self::Error>> + Send;

    /// Release those assignments of an item that [`Assignments::release`] would and whose person
    /// is in `who`, compared without case, keeping everybody else's.
    fn release_named(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Reading the body of a document published on an issue, so the plane can append to it.
///
/// It is not part of [`Tracker`]: only the plane reads artefact bodies, so a [`Tracker`] bound
/// alone does not give it.
///
/// ```compile_fail
/// use mintswarm_domain::ids::IssueNumber;
/// use mintswarm_domain::tracker::{ArtifactReads, Tracker};
///
/// fn read<T: Tracker>(tracker: &T) {
///     let _ = tracker.read_artifact(IssueNumber(1), 1);
/// }
/// ```
pub trait ArtifactReads: TrackerBase {
    /// The artifact numbered `number` on `issue` (its per-issue number, as in
    /// [`ArtifactSummary::number`]), with its body.
    fn read_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
    ) -> impl Future<Output = Result<Artifact, Self::Error>> + Send;
}

/// Reacting to comments.
///
/// It is not part of [`Tracker`]: only the plane reacts, so a [`Tracker`] bound alone does not
/// give it.
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Reactions, Tracker};
///
/// fn react<T: Tracker>(tracker: &T) {
///     let _ = tracker.react_plus_one(1);
/// }
/// ```
pub trait Reactions: TrackerBase {
    /// Reacts `+1` to the comment `comment_id`. It is idempotent: a comment that already
    /// carries the tracker's own `+1` keeps that one reaction, and the call succeeds.
    fn react_plus_one(
        &self,
        comment_id: u64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Changing the body of an existing comment or artifact.
///
/// It is kept apart from [`Reactions`] and [`Collaborators`] so that a runner may implement it
/// under the cross-App fallback, editing what its own App posted, without the other two.
pub trait CommentEdits: TrackerBase {
    /// Sets the body of the comment `comment_id` to `body`; returns the comment as the tracker
    /// then holds it.
    fn edit_comment(
        &self,
        comment_id: u64,
        body: String,
    ) -> impl Future<Output = Result<Comment, Self::Error>> + Send;

    /// Sets the body of the artifact numbered `number` on `issue` (its per-issue number, as in
    /// [`ArtifactSummary::number`]) to `body`, in place; returns the artifact as the tracker
    /// then holds it.
    fn update_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
        body: String,
    ) -> impl Future<Output = Result<Artifact, Self::Error>> + Send;
}

/// Reading and rewriting an issue's body.
///
/// It is not part of [`Tracker`]: only the plane rewrites a tracking item's body, to neutralise
/// the source references a person wrote in it, so a [`Tracker`] bound alone does not give it. A
/// write-capable implementer writes the body as it is neutralised for the issue surface.
///
/// ```compile_fail
/// use mintswarm_domain::ids::IssueNumber;
/// use mintswarm_domain::tracker::{IssueBodies, Tracker};
///
/// fn rewrite<T: Tracker>(tracker: &T) {
///     let _ = tracker.rewrite_issue_body(IssueNumber(1), String::new());
/// }
/// ```
pub trait IssueBodies: TrackerBase {
    /// The body of `issue` alone, without its comments.
    fn read_issue_body(
        &self,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<String, Self::Error>> + Send;

    /// Sets the body of `issue` to `body`; returns the body as the tracker then holds it.
    fn rewrite_issue_body(
        &self,
        issue: IssueNumber,
        body: String,
    ) -> impl Future<Output = Result<String, Self::Error>> + Send;
}

/// Who may act on the repository, and which issue an issue belongs to.
///
/// It is not part of [`Tracker`]: only the plane reads them, so a [`Tracker`] bound alone does
/// not give it.
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Collaborators, Login, Tracker};
///
/// fn role<T: Tracker>(tracker: &T) {
///     let _ = tracker.read_permission(Login("someone".into()));
/// }
/// ```
pub trait Collaborators: TrackerBase {
    /// `login`'s role on the repository; a login that is no collaborator, or no user, is
    /// [`RepoRole::NoAccess`].
    fn read_permission(
        &self,
        login: Login,
    ) -> impl Future<Output = Result<RepoRole, Self::Error>> + Send;

    /// The issue's parent issue with its author, or `None` when it has none.
    fn read_parent(
        &self,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Option<ParentIssue>, Self::Error>> + Send;
}

/// A role's field on an issue, design §4.6.
pub trait Fields: Send + Sync {
    /// The value of a role's field on an issue, design §4.6.
    fn read_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> impl Future<Output = Result<FieldRead, FieldError>> + Send;

    /// Set a role's field on an issue to the named option; `None` clears the field.
    ///
    /// It is never called for a read-only role.
    fn set_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        option: Option<&str>,
    ) -> impl Future<Output = Result<(), FieldError>> + Send;
}

/// The changes of a role's field on an issue, read from the tracker's timeline.
///
/// It is not part of [`Tracker`]: only the plane's approvals evaluator reads a field's history,
/// to know the `msw-state` value at a command's time, so a [`Tracker`] bound alone does not give
/// it.
///
/// ```compile_fail
/// use mintswarm_domain::field::FieldRef;
/// use mintswarm_domain::ids::IssueNumber;
/// use mintswarm_domain::tracker::{FieldHistory, Tracker};
///
/// fn history<T: Tracker>(tracker: &T, field: &FieldRef) {
///     let _ = tracker.read_field_history(IssueNumber(1), field);
/// }
/// ```
pub trait FieldHistory: TrackerBase {
    /// Every change of `field` on `issue`, in timeline order: label events in labels mode, the
    /// issue field's added, changed and removed events in field mode. Changes of other labels
    /// and other fields are left out.
    fn read_field_history(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> impl Future<Output = Result<Vec<FieldChange>, Self::Error>> + Send;
}

/// Who set the labels an issue carries, read from the tracker's history.
///
/// It is not part of [`Tracker`]: a tracker may keep no history of its labels, and one that
/// cannot name a label's setter makes no issue eligible for work.
///
/// ```compile_fail
/// use mintswarm_domain::ids::IssueNumber;
/// use mintswarm_domain::tracker::{LabelHistory, Tracker};
///
/// fn setters<T: Tracker>(tracker: &T) {
///     let _ = tracker.read_label_setters(IssueNumber(1), &[]);
/// }
/// ```
pub trait LabelHistory: TrackerBase {
    /// Who set each of `labels`, which `issue` carries now. Every label asked for is in the
    /// answer.
    fn read_label_setters(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> impl Future<Output = Result<LabelSetters, Self::Error>> + Send;
}

/// The issue tracker: every capability at once. Any type implementing them all is one.
pub trait Tracker:
    Issues + Links + PullLinks + Statuses + Comments + Artifacts + Assignments + Fields
{
}

impl<T> Tracker for T where
    T: Issues + Links + PullLinks + Statuses + Comments + Artifacts + Assignments + Fields
{
}

/// A pull request to open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPr {
    pub branch: BranchName,
    pub base: BranchName,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// A review of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: u64,
    pub author: Login,
    /// For example `APPROVED` or `CHANGES_REQUESTED`.
    pub state: String,
    /// RFC 3339; `None` while pending.
    pub submitted_at: Option<String>,
    pub commit: Option<RevId>,
    pub url: String,
    /// Whether the author is a bot: a `Bot` account, or a login ending in `[bot]`.
    #[serde(default)]
    pub author_is_bot: bool,
    /// The review's body; empty when it has none.
    #[serde(default)]
    pub body: String,
}

/// A comment on a pull request's diff, part of a review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: u64,
    /// The review the comment belongs to, if any.
    pub review: Option<u64>,
    pub author: Login,
    /// Whether the author is a bot, as for [`Review::author_is_bot`].
    pub author_is_bot: bool,
    pub body: String,
    /// RFC 3339.
    pub created_at: String,
    /// RFC 3339.
    pub updated_at: String,
    pub url: String,
}

/// A review thread on a pull request and whether it is resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewThread {
    /// The host's id of the thread.
    pub id: String,
    pub resolved: bool,
    /// The login of the author of the thread's first comment, as the host's thread read names
    /// it: GitHub's GraphQL gives an App's login without the `[bot]` suffix. `None` when the
    /// thread has no comment or its author was deleted.
    #[serde(default)]
    pub first_author: Option<Login>,
    /// The body of the thread's first comment; `None` when it has no comment.
    #[serde(default)]
    pub first_body: Option<String>,
    /// The logins of the authors of the comments after the first, in host order, named as
    /// [`ReviewThread::first_author`] is. `None` is an author the read does not name: a deleted
    /// account, or the comments of a long thread past those it read.
    #[serde(default)]
    pub later_authors: Vec<Option<Login>>,
}

/// The people and teams a pull request's review is requested from and not yet given by.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedReviewers {
    pub users: Vec<Login>,
    /// Team slugs.
    pub teams: Vec<String>,
    /// The logins among `users` that are bots, as [`is_bot`] decides.
    #[serde(default)]
    pub bots: Vec<Login>,
}

/// A check run on a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    pub id: u64,
    pub name: String,
    /// For example `queued`, `in_progress` or `completed`.
    pub status: String,
    /// How the run ended (`success`, `failure`, ...); `None` until it completes.
    pub conclusion: Option<String>,
    /// The slug of the app that made the run.
    pub app: Option<String>,
    /// The id of the check suite the run belongs to.
    pub suite: Option<u64>,
}

/// A check suite on a commit: one app's runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSuite {
    pub id: u64,
    /// The slug of the app the suite belongs to, which names it.
    pub app: Option<String>,
    /// For example `queued`, `in_progress` or `completed`.
    pub status: Option<String>,
    /// How the suite ended; `None` until it completes.
    pub conclusion: Option<String>,
    /// How many runs the suite's latest attempt holds.
    pub latest_check_runs_count: u64,
}

/// Whether a check run or suite was made by a keeper App: its App slug, `app`, is one of
/// `keeper_apps`, the slugs `tracker.actions.merge.apps` lists. Slugs compare exactly; a run or
/// suite with no App is never the keeper's.
pub fn is_keeper_app(app: Option<&str>, keeper_apps: &[String]) -> bool {
    app.is_some_and(|app| keeper_apps.iter().any(|keeper| keeper == app))
}

/// Whether a check reader skips the check run named `name`, made by the App `app`: it is a keeper
/// check (see [`is_keeper_app`]) whose name `required`, the names
/// `tracker.actions.merge.required_checks` lists, does not hold. Names compare exactly. A run by
/// any other App, or by none, is never skipped.
pub fn skips_keeper_check(
    app: Option<&str>,
    name: &str,
    keeper_apps: &[String],
    required: &[String],
) -> bool {
    is_keeper_app(app, keeper_apps) && !required.iter().any(|listed| listed == name)
}

/// The commit statuses on a commit, combined.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombinedStatus {
    /// The combined state: `success`, `failure` or `pending`.
    pub state: String,
    /// How many statuses the host counts; the list may hold fewer.
    pub total_count: u64,
    /// The latest status of each context, with source `status`.
    pub statuses: Vec<CheckState>,
}

/// A file a pull request changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    /// The path before a rename; `None` for any other change.
    pub previous_path: Option<String>,
    /// For example `added`, `modified`, `removed` or `renamed`.
    pub status: String,
}

impl ChangedFile {
    /// Every path the change touches: the path, and the previous one of a rename.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.path.as_str()).chain(self.previous_path.as_deref())
    }
}

/// A pull request's own fields, without its reviews or checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullDetail {
    pub number: PrNumber,
    pub url: String,
    pub title: String,
    pub state: String,
    pub draft: bool,
    pub base: BranchName,
    pub branch: BranchName,
    pub head: RevId,
    /// The head's repository, in `owner/name` form; `None` when it was deleted.
    pub head_repo: Option<String>,
    pub labels: Vec<String>,
    /// Whether it can be merged; `None` while the host is still working it out.
    pub mergeable: Option<bool>,
    pub mergeable_state: Option<String>,
    pub merged: bool,
    /// The merge commit once merged; before that, the host's test merge, if any.
    pub merge_commit: Option<RevId>,
    /// How many files it changes, as the host counts them.
    pub changed_files: u64,
    /// The login that opened it; `None` when the account was deleted.
    pub author: Option<Login>,
    /// Its body; empty when it has none.
    pub body: String,
    /// When it was opened, as the host stamps it (`YYYY-MM-DDTHH:MM:SSZ` on GitHub); empty
    /// when the read gives none.
    pub created_at: String,
    /// When it was merged; `None` unless it was.
    pub merged_at: Option<String>,
    /// The login that merged it; `None` unless it was merged.
    pub merged_by: Option<Login>,
    /// When the host last updated it, as `YYYY-MM-DDTHH:MM:SSZ`; `None` when the read gives
    /// none.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// When it was closed, merged included, as `YYYY-MM-DDTHH:MM:SSZ`; `None` while it is open.
    #[serde(default)]
    pub closed_at: Option<String>,
}

/// A pull request merged, with its merge commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Merged {
    pub sha: RevId,
}

/// A check run or commit status on a pull request's head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckState {
    pub name: String,
    /// How the check ended (`success`, `failure`, a status's `error`, ...); `None` while it
    /// is still running or pending.
    pub conclusion: Option<String>,
    /// `check-run` or `status`.
    pub source: String,
    pub app: Option<String>,
}

/// A pull request as the pipeline reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: PrNumber,
    pub url: String,
    pub branch: BranchName,
    pub base: BranchName,
    pub head: RevId,
    pub title: String,
    pub state: String,
    pub draft: bool,
    pub mergeable_state: Option<String>,
    pub reviews: Vec<Review>,
    pub requested_reviewers: Vec<Login>,
    pub checks: Vec<CheckState>,
}

/// How a merge the host answered ended: merged, or refused for one of two reasons.
///
/// A failure that leaves the merge's fate unknown is the tracker's error instead; see
/// [`Merges::may_have_landed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// The pull request was merged, with this merge commit.
    Merged(Merged),
    /// The pull request's head is no longer the sha the merge was pinned to; nothing merged.
    HeadMoved,
    /// The host refused the merge as the pull request stands; nothing merged.
    NotMergeable,
}

/// A pull request's reviews, review comments and threads, requested reviewers, and the checks
/// and statuses on a commit.
///
/// It is not part of [`Tracker`]: only the plane reads them, so a [`Tracker`] bound alone does
/// not give it.
///
/// ```compile_fail
/// use mintswarm_domain::ids::PrNumber;
/// use mintswarm_domain::tracker::{Reviews, Tracker};
///
/// fn reviews<T: Tracker>(tracker: &T) {
///     let _ = tracker.read_reviews(PrNumber(1));
/// }
/// ```
pub trait Reviews: TrackerBase {
    /// The pull request's own fields.
    fn read_pull(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<PullDetail, Self::Error>> + Send;

    /// Every review of the pull request, in the host's order.
    fn read_reviews(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<Review>, Self::Error>> + Send;

    /// Every comment on the pull request's diff.
    fn read_review_comments(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<ReviewComment>, Self::Error>> + Send;

    /// Every review thread on the pull request, and whether each is resolved.
    fn read_review_threads(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<ReviewThread>, Self::Error>> + Send;

    /// The people and teams the pull request's review is still requested from.
    fn read_requested_reviewers(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<RequestedReviewers, Self::Error>> + Send;

    /// The latest check runs on the commit `sha`.
    fn read_check_runs(
        &self,
        sha: RevId,
    ) -> impl Future<Output = Result<Vec<CheckRun>, Self::Error>> + Send;

    /// The check suites on the commit `sha`.
    fn read_check_suites(
        &self,
        sha: RevId,
    ) -> impl Future<Output = Result<Vec<CheckSuite>, Self::Error>> + Send;

    /// The commit statuses on the commit `sha`, combined.
    fn read_statuses(
        &self,
        sha: RevId,
    ) -> impl Future<Output = Result<CombinedStatus, Self::Error>> + Send;
}

/// The CODEOWNERS file at a commit, and the paths a pull request changes.
///
/// It is not part of [`Tracker`]: only the plane reads them, so a [`Tracker`] bound alone does
/// not give it.
///
/// ```compile_fail
/// use mintswarm_domain::ids::RevId;
/// use mintswarm_domain::tracker::{CodeOwners, Tracker};
///
/// fn owners<T: Tracker>(tracker: &T) {
///     let _ = tracker.read_codeowners(RevId("0".repeat(40)));
/// }
/// ```
pub trait CodeOwners: TrackerBase {
    /// The CODEOWNERS file in force at commit `rev`: the first of
    /// [`CODEOWNERS_PATHS`](crate::hosting::CODEOWNERS_PATHS) that holds a file, or `None` when
    /// none does. `rev` must be a full commit id; a moving ref such as a branch name is refused
    /// before the host is asked.
    fn read_codeowners(
        &self,
        rev: RevId,
    ) -> impl Future<Output = Result<Option<CodeOwnersFile>, Self::Error>> + Send;

    /// Every file the pull request changes.
    fn read_changed_files(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<ChangedFile>, Self::Error>> + Send;
}

/// Merging pull requests.
///
/// It is not part of [`Tracker`], and the runner never implements it: only the plane merges
/// (design §13 P4), so a [`Tracker`] bound alone does not give it.
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Merges, Tracker};
///
/// fn merges<M: Merges>() {}
///
/// fn tracker<T: Tracker>() {
///     merges::<T>();
/// }
/// ```
///
/// A merge takes its title and message only as the neutraliser wrote them, so a plain text is
/// refused:
///
/// ```compile_fail
/// use mintswarm_domain::ids::{PrNumber, RevId};
/// use mintswarm_domain::source_ref::Surface;
/// use mintswarm_domain::tracker::Merges;
///
/// async fn merge<M: Merges>(tracker: &M, token: &M::MergeToken) {
///     let message = tracker.neutralise("", Surface::SquashMessage);
///     let _ = tracker
///         .merge(token, PrNumber(1), RevId("0".repeat(40)), String::new(), message)
///         .await;
/// }
/// ```
pub trait Merges: TrackerBase {
    /// The credential a merge is made with, which its caller mints and passes in.
    type MergeToken: Send + Sync;

    /// `text` as this tracker writes it on `surface`: neutralised for the repository it lands
    /// on and the sources it reads from.
    fn neutralise(&self, text: &str, surface: Surface) -> Neutralised;

    /// The commits of pull request `pr`, oldest first. A host that lists only so many commits
    /// of a pull request (GitHub: 250) fails the read of a longer one rather than give part of
    /// its list.
    fn read_pull_commits(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<PrCommit>, Self::Error>> + Send;

    /// Squash-merges `pr` if its head is still `sha`, with `title` as the squash commit's title
    /// and `message` as its message, both sent as they are, so the host's default message is
    /// never used. The call uses `token` and mints nothing. A host refusal is an
    /// [`MergeOutcome`]; an error may leave the merge's fate unknown, which
    /// [`Merges::may_have_landed`] tells.
    fn merge(
        &self,
        token: &Self::MergeToken,
        pr: PrNumber,
        sha: RevId,
        title: Neutralised,
        message: Neutralised,
    ) -> impl Future<Output = Result<MergeOutcome, Self::Error>> + Send;

    /// Whether a merge that failed with `error` may have landed all the same, so the caller
    /// must read the pull request back to learn whether it merged.
    fn may_have_landed(error: &Self::Error) -> bool;
}

/// Reading one issue or pull request comment by its id.
///
/// It is not part of [`Tracker`]: only the plane reads a comment it was pointed at, so a
/// [`Tracker`] bound alone does not give it.
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{CommentReads, Tracker};
///
/// fn comment<T: Tracker>(tracker: &T) {
///     let _ = tracker.read_comment(1);
/// }
/// ```
pub trait CommentReads: TrackerBase {
    /// The issue or pull request comment `id` of the repository; `None` when there is no such
    /// comment.
    fn read_comment(
        &self,
        id: u64,
    ) -> impl Future<Output = Result<Option<Comment>, Self::Error>> + Send;
}

/// Answering and resolving a pull request's review threads.
///
/// It is not part of [`Tracker`], so a [`Tracker`] bound alone does not give it, and the runner
/// does not implement it: the keeper's `tool land` and judged landing, and its `tool
/// settle-threads` before approval is asked, resolve threads through it, while `tool address`
/// resolves its round's fixed threads with the GitHub client directly.
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{ThreadWrites, Tracker};
///
/// fn resolve<T: Tracker>(tracker: &T) {
///     let _ = tracker.reply_and_resolve("PRRT_1".to_owned(), "Fixed.".to_owned());
/// }
/// ```
pub trait ThreadWrites: TrackerBase {
    /// Replies `body` in the review thread `thread_id` (the host's id, as
    /// [`ReviewThread::id`]), then resolves it.
    fn reply_and_resolve(
        &self,
        thread_id: String,
        body: String,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Approving a pull request at a commit: the keeper's review when a judged landing's checks all
/// hold.
///
/// It is not part of [`Tracker`], and the runner never implements it: only the plane approves a
/// pull request, so a [`Tracker`] bound alone does not give it.
///
/// ```compile_fail
/// use mintswarm_domain::ids::{PrNumber, RevId};
/// use mintswarm_domain::tracker::{ReviewApprovals, Tracker};
///
/// fn approve<T: Tracker>(tracker: &T) {
///     let _ = tracker.approve(PrNumber(1), RevId("a".repeat(40)), "Approved.".to_owned());
/// }
/// ```
pub trait ReviewApprovals: TrackerBase {
    /// Submits a review of `pr` that approves it at `sha`, with `body`, as the tracker's own
    /// login; returns the review the host made.
    fn approve(
        &self,
        pr: PrNumber,
        sha: RevId,
        body: String,
    ) -> impl Future<Output = Result<Review, Self::Error>> + Send;
}

/// Requesting a pull request's review from people: the code owners the keeper chose, or a person
/// whose approval was dismissed, who need not be one of them.
///
/// It is not part of [`Tracker`], and the runner never implements it: only the plane requests
/// review, so a [`Tracker`] bound alone does not give it.
///
/// ```compile_fail
/// use mintswarm_domain::ids::PrNumber;
/// use mintswarm_domain::tracker::{Login, ReviewRequests, Tracker};
///
/// fn request<T: Tracker>(tracker: &T) {
///     let _ = tracker.request_reviewers(PrNumber(1), vec![Login("alice".into())]);
/// }
/// ```
pub trait ReviewRequests: TrackerBase {
    /// Requests review of `pr` from `logins`, whether or not they reviewed it before. A login
    /// already requested stays requested once. The host's answer must name every login sent,
    /// compared without regard to ASCII case, or the call fails.
    fn request_reviewers(
        &self,
        pr: PrNumber,
        logins: Vec<Login>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Reading the teams of the repository's owner.
pub trait Teams: TrackerBase {
    /// Every member of the repository owner's team `slug`, as the host lists them, bots
    /// included.
    fn read_team_members(
        &self,
        slug: &str,
    ) -> impl Future<Output = Result<Vec<Login>, Self::Error>> + Send;
}

/// An event of a pull request's timeline that says whose review was requested, submitted or
/// dismissed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewTimelineEvent {
    /// A person's or bot's review was requested.
    Requested {
        /// Who was asked.
        login: Login,
    },
    /// A review was submitted.
    Reviewed {
        /// Who reviewed.
        login: Login,
        /// The review's state now, not when it was submitted, as the host's timeline spells it,
        /// such as `approved`, or `dismissed` for one dismissed since.
        state: String,
    },
    /// A review was dismissed.
    Dismissed {
        /// The review's id, as [`Review::id`].
        review: u64,
        /// The review's state before the dismissal, as the host spells it, such as `approved`.
        was: String,
        /// The commit whose push dismissed the review; `None` when no push did.
        commit: Option<RevId>,
    },
}

/// Reading which reviews of a pull request were requested, submitted and dismissed, in what
/// order.
///
/// It is not part of [`Tracker`], and the runner never implements it: only the plane asks for a
/// review again, so a [`Tracker`] bound alone does not give it.
///
/// ```compile_fail
/// use mintswarm_domain::ids::PrNumber;
/// use mintswarm_domain::tracker::{ReviewTimeline, Tracker};
///
/// fn read<T: Tracker>(tracker: &T) {
///     let _ = tracker.read_review_timeline(PrNumber(1));
/// }
/// ```
pub trait ReviewTimeline: TrackerBase {
    /// The review requests, reviews and dismissals of `pr`, in timeline order. Requests of a team
    /// and reviews whose author the host no longer names are left out.
    fn read_review_timeline(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<ReviewTimelineEvent>, Self::Error>> + Send;
}

/// The code host. It declares no merge: the runner never merges.
pub trait CodeHost: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Open a pull request, or return the branch's existing one.
    fn open_pr(&self, pr: NewPr) -> impl Future<Output = Result<PullRequest, Self::Error>> + Send;

    fn mark_ready(&self, pr: PrNumber) -> impl Future<Output = Result<(), Self::Error>> + Send;

    fn request_review(
        &self,
        pr: PrNumber,
        reviewers: Vec<Login>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Reviews, requested reviewers, mergeable state, and checks and statuses.
    fn read_pr(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<PullRequest, Self::Error>> + Send;
}

/// The read-only handle the plane gets for a source tracker (design #900, §9.2 layer 1): it
/// reads an issue, the issues ready to be picked up and a comment, and nothing else.
///
/// It wraps a private `Arc<T>` and gives no way to reach it, and it implements no trait, so it
/// cannot stand where any write capability is required. It reads through the inner value:
///
/// ```
/// use mintswarm_domain::ids::IssueNumber;
/// use mintswarm_domain::tracker::{CommentReads, Issues, SourceTracker};
///
/// async fn read<T: Issues + CommentReads>(source: &SourceTracker<T>) -> Result<(), T::Error> {
///     let _issue = source.read_issue(IssueNumber(1), None).await?;
///     let _ready = source.fetch_ready().await?;
///     let _comment = source.read_comment(1).await?;
///     Ok(())
/// }
/// ```
///
/// A `SourceTracker` is not [`Issues`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Issues, SourceTracker};
///
/// fn writes<W: Issues>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Links`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Links, SourceTracker};
///
/// fn writes<W: Links>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`PullLinks`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{PullLinks, SourceTracker};
///
/// fn writes<W: PullLinks>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Statuses`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Statuses, SourceTracker};
///
/// fn writes<W: Statuses>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Comments`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Comments, SourceTracker};
///
/// fn writes<W: Comments>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Artifacts`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Artifacts, SourceTracker};
///
/// fn writes<W: Artifacts>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Assignments`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Assignments, SourceTracker};
///
/// fn writes<W: Assignments>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`CommentEdits`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{CommentEdits, SourceTracker};
///
/// fn writes<W: CommentEdits>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Fields`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Fields, SourceTracker};
///
/// fn writes<W: Fields>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Merges`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Merges, SourceTracker};
///
/// fn writes<W: Merges>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`ThreadWrites`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{ThreadWrites, SourceTracker};
///
/// fn writes<W: ThreadWrites>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`ReviewApprovals`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{ReviewApprovals, SourceTracker};
///
/// fn writes<W: ReviewApprovals>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`ReviewRequests`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{ReviewRequests, SourceTracker};
///
/// fn writes<W: ReviewRequests>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Reactions`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Reactions, SourceTracker};
///
/// fn writes<W: Reactions>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`CodeHost`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{CodeHost, SourceTracker};
///
/// fn writes<W: CodeHost>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
///
/// A `SourceTracker` is not [`Tracker`]:
///
/// ```compile_fail
/// use mintswarm_domain::tracker::{Tracker, SourceTracker};
///
/// fn writes<W: Tracker>(_: &W) {}
///
/// fn hand(source: &SourceTracker<()>) {
///     writes(source);
/// }
/// ```
pub struct SourceTracker<T> {
    inner: Arc<T>,
}

impl<T> SourceTracker<T> {
    /// The read-only handle over `inner`.
    pub fn new(inner: Arc<T>) -> Self {
        SourceTracker { inner }
    }
}

impl<T: Issues> SourceTracker<T> {
    /// An issue and its comments since a cursor, as [`Issues::read_issue`].
    pub async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, T::Error> {
        self.inner.read_issue(issue, since).await
    }

    /// The issues ready to be picked up, as [`Issues::fetch_ready`].
    pub async fn fetch_ready(&self) -> Result<Vec<Issue>, T::Error> {
        self.inner.fetch_ready().await
    }
}

impl<T: CommentReads> SourceTracker<T> {
    /// The comment `id`, as [`CommentReads::read_comment`].
    pub async fn read_comment(&self, id: u64) -> Result<Option<Comment>, T::Error> {
        self.inner.read_comment(id).await
    }
}

/// The refusal a request for a source tracker's write handle gets: mintswarm never writes to a
/// source (design #900). It names the tracker's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceWriteRefused {
    key: TrackerKey,
}

impl SourceWriteRefused {
    /// The refusal of a write to the source tracker `key`.
    pub fn new(key: TrackerKey) -> Self {
        SourceWriteRefused { key }
    }

    /// The source tracker's key.
    pub fn key(&self) -> &TrackerKey {
        &self.key
    }
}

impl fmt::Display for SourceWriteRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the tracker `{}` is a source tracker, and mintswarm never writes to it",
            self.key
        )
    }
}

impl std::error::Error for SourceWriteRefused {}

#[cfg(test)]
mod tests {
    use super::{IssueType, KindSource, Kinds, RepoRole};

    #[test]
    fn name_of_gives_the_mapped_name_in_either_mode() {
        let names = [
            (IssueType::Plan, "Epic".to_owned()),
            (IssueType::Implementation, "Task".to_owned()),
        ];
        let types = Kinds::issue_types(names.clone());
        let labels = Kinds::labels(names);
        assert_eq!(types.source(), KindSource::IssueTypes);
        assert_eq!(labels.source(), KindSource::Labels);
        for kinds in [types, labels] {
            assert_eq!(kinds.name_of(IssueType::Plan), Some("Epic"));
            assert_eq!(kinds.name_of(IssueType::Implementation), Some("Task"));
            assert_eq!(kinds.name_of(IssueType::Design), None);
        }
    }

    #[test]
    fn only_admin_maintain_and_write_can_write() {
        for (role, writes) in [
            (RepoRole::Admin, true),
            (RepoRole::Maintain, true),
            (RepoRole::Write, true),
            (RepoRole::Triage, false),
            (RepoRole::Read, false),
            (RepoRole::NoAccess, false),
        ] {
            assert_eq!(role.can_write(), writes, "{role:?}");
        }
    }
}
