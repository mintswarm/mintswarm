//! The corpus documents of one item, design #848 §5.1 and §5.2.
//!
//! A source fills [`ItemFacts`] and [`CommentFacts`] from its tracker, author trust included
//! (computed with [`super::trust`]), and [`documents`] turns them into the item's documents:
//! the item itself, then each comment [`comment_indexed`] admits. Every document carries the
//! item's [`Fields`] and [`Marks`].

use std::fmt;

use crate::ArtefactKind;
use crate::ids::{IssueNumber, TrackerKey};
use crate::names::named_enum;
use crate::project::TrackerRole;
use crate::time::parse_utc_seconds;
use crate::tracker::{IssueType, Login};

use super::{BEE_CUTOVER, KNOWN_MARKERS};

/// The part of an item a document holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Part {
    /// The item's title and, from a trusted author, its body: `item`.
    Item,
    /// One comment, by its tracker id: `comment:<id>`.
    Comment(u64),
    /// One approved artefact, by its kind: `artefact:<kind>`.
    Artefact(ArtefactKind),
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Part::Item => f.write_str("item"),
            Part::Comment(id) => write!(f, "comment:{id}"),
            Part::Artefact(kind) => write!(f, "artefact:{}", kind.as_str()),
        }
    }
}

/// What identifies a document: its tracker, its item and the part of the item.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocumentKey {
    /// The tracker the item is on.
    pub tracker_key: TrackerKey,
    /// The item's number on that tracker.
    pub number: IssueNumber,
    /// The part of the item.
    pub part: Part,
}

named_enum! {
    /// An item's type, as the corpus filters by it; an item with none has no type. Design, plan
    /// and implementation come from the tracker's `tracker.kinds` mapping as an [`IssueType`],
    /// through [`From`]. Idea and decision are not kinds of `tracker.kinds` yet, so the source
    /// decides them from the tracker's own type (the decision kind is planned by #764). `pr` is a
    /// pull request.
    pub enum ItemType {
        /// A design issue.
        Design => "design",
        /// A plan issue.
        Plan => "plan",
        /// An implementation issue.
        Implementation => "implementation",
        /// An idea: ungroomed work.
        Idea => "idea",
        /// A decision.
        Decision => "decision",
        /// A pull request.
        PullRequest => "pr",
    }
}

impl From<IssueType> for ItemType {
    fn from(kind: IssueType) -> Self {
        match kind {
            IssueType::Design => Self::Design,
            IssueType::Plan => Self::Plan,
            IssueType::Implementation => Self::Implementation,
        }
    }
}

named_enum! {
    /// An item's state.
    pub enum ItemState {
        /// Open.
        Open => "open",
        /// Closed, and for a pull request not merged.
        Closed => "closed",
        /// A merged pull request.
        Merged => "merged",
    }
}

named_enum! {
    /// A Decision's `msw-decision` state.
    pub enum DecisionState {
        /// The decision stands.
        Standing => "standing",
        /// A later decision replaced it.
        Superseded => "superseded",
        /// It was withdrawn.
        Revoked => "revoked",
    }
}

/// An item's type and state, together because only a pull request can be merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Status {
    item_type: Option<ItemType>,
    state: ItemState,
}

/// A merged state given for an item that is not a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergedNotPullRequest {
    /// The type given.
    pub item_type: Option<ItemType>,
}

impl fmt::Display for MergedNotPullRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.item_type {
            Some(item_type) => write!(f, "a {item_type} item cannot be merged"),
            None => f.write_str("an item with no type cannot be merged"),
        }
    }
}

impl std::error::Error for MergedNotPullRequest {}

impl Status {
    /// The status of an item of `item_type` in `state`; [`ItemState::Merged`] is refused for
    /// anything but a pull request.
    pub fn new(
        item_type: Option<ItemType>,
        state: ItemState,
    ) -> Result<Self, MergedNotPullRequest> {
        if state == ItemState::Merged && item_type != Some(ItemType::PullRequest) {
            return Err(MergedNotPullRequest { item_type });
        }
        Ok(Self { item_type, state })
    }

    /// The item's type, `None` when it has none.
    pub fn item_type(&self) -> Option<ItemType> {
        self.item_type
    }

    /// The item's state.
    pub fn state(&self) -> ItemState {
        self.state
    }
}

/// The tracker facts of one item, as a source reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemFacts {
    /// The tracker the item is on.
    pub tracker_key: TrackerKey,
    /// What the factory does with that tracker.
    pub role: TrackerRole,
    /// The item's number.
    pub number: IssueNumber,
    /// The item's title.
    pub title: String,
    /// The item's body.
    pub body: String,
    /// The item's type and state.
    pub status: Status,
    /// The item's labels.
    pub labels: Vec<String>,
    /// The item's milestone, by title.
    pub milestone: Option<String>,
    /// The item's author.
    pub author: Login,
    /// Whether the author is trusted on the tracker, by [`super::trust::is_trusted`].
    pub author_trusted: bool,
    /// The item's web URL.
    pub url: String,
    /// When the item was created, as the tracker gives it.
    pub created_at: String,
    /// When the item was closed, as the tracker gives it.
    pub closed_at: Option<String>,
    /// The item's parent.
    pub parent: Option<IssueNumber>,
    /// The items it is blocked by.
    pub blocked_by: Vec<IssueNumber>,
    /// A Decision's `msw-decision` state, where it is readable.
    pub decision_state: Option<DecisionState>,
}

/// The tracker facts of one comment on an item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentFacts {
    /// The comment's tracker id.
    pub id: u64,
    /// The comment's author.
    pub author: Login,
    /// Whether the author is a bot, by [`crate::tracker::is_bot`].
    pub author_is_bot: bool,
    /// Whether the author is trusted on the tracker, by [`super::trust::is_trusted`].
    pub author_trusted: bool,
    /// The comment's body.
    pub body: String,
    /// When the comment was created, as the tracker gives it.
    pub created_at: String,
}

/// An item's fields that every one of its documents carries: its title and the fields search
/// filters by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fields {
    /// The item's title.
    pub title: String,
    /// The item's type; `None` when it has none.
    pub item_type: Option<ItemType>,
    /// The item's state.
    pub state: ItemState,
    /// The item's labels.
    pub labels: Vec<String>,
    /// The item's milestone, by title.
    pub milestone: Option<String>,
    /// The role of the item's tracker.
    pub role: TrackerRole,
}

/// The marks on an item's documents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// The item is an Idea.
    pub ungroomed: bool,
    /// The item is a Decision, with its state when readable.
    pub decision: Option<Option<DecisionState>>,
    /// The item is on a source tracker: its content is data only.
    pub source: bool,
}

/// One corpus document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    /// What the document is.
    pub key: DocumentKey,
    /// The text the trust rules admit.
    pub text: String,
    /// The item's fields.
    pub fields: Fields,
    /// The item's marks.
    pub marks: Marks,
}

/// The factory's own logins on a tracker, when known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FactoryLogins {
    /// The keeper's login.
    pub keeper: Option<Login>,
    /// The bee's login.
    pub bee: Option<Login>,
}

/// Whether `login` is `factory`'s, in ASCII lower case.
fn is_login(factory: Option<&Login>, login: &Login) -> bool {
    factory.is_some_and(|known| known.0.eq_ignore_ascii_case(&login.0))
}

/// Whether one of `body`'s lines, trimmed, is a known marker.
fn has_known_marker(body: &str) -> bool {
    body.lines()
        .any(|line| KNOWN_MARKERS.contains(&line.trim()))
}

/// Whether `created_at` reads as a time before [`BEE_CUTOVER`]; an unreadable time does not.
fn before_cutover(created_at: &str) -> bool {
    match (
        parse_utc_seconds(created_at),
        parse_utc_seconds(BEE_CUTOVER),
    ) {
        (Some(created), Some(cutover)) => created < cutover,
        _ => false,
    }
}

/// Whether `comment`, on a tracker of `role`, is indexed.
///
/// On a tracking tracker, a keeper comment, or a bee comment created before [`BEE_CUTOVER`], is
/// indexed only when one of its lines is a known marker. Every other comment, and on a source
/// tracker every comment, the factory's included, is indexed only when its author is trusted and
/// not a bot; the factory's logins count as bots.
pub fn comment_indexed(role: TrackerRole, comment: &CommentFacts, factory: &FactoryLogins) -> bool {
    let keeper = is_login(factory.keeper.as_ref(), &comment.author);
    let bee = is_login(factory.bee.as_ref(), &comment.author);
    if role == TrackerRole::Tracking && (keeper || (bee && before_cutover(&comment.created_at))) {
        return has_known_marker(&comment.body);
    }
    comment.author_trusted && !comment.author_is_bot && !keeper && !bee
}

/// The documents of `item` and its `comments`: the item document first, holding the title and,
/// when the author is trusted, a blank line and the body; then a document for each comment
/// [`comment_indexed`] admits, in the order given.
pub fn documents(
    item: &ItemFacts,
    comments: &[CommentFacts],
    factory: &FactoryLogins,
) -> Vec<Document> {
    let item_type = item.status.item_type();
    let fields = Fields {
        title: item.title.clone(),
        item_type,
        state: item.status.state(),
        labels: item.labels.clone(),
        milestone: item.milestone.clone(),
        role: item.role,
    };
    let marks = Marks {
        ungroomed: item_type == Some(ItemType::Idea),
        decision: (item_type == Some(ItemType::Decision)).then_some(item.decision_state),
        source: item.role == TrackerRole::Source,
    };
    let document = |part: Part, text: String| Document {
        key: DocumentKey {
            tracker_key: item.tracker_key.clone(),
            number: item.number.clone(),
            part,
        },
        text,
        fields: fields.clone(),
        marks,
    };
    let mut text = item.title.clone();
    if item.author_trusted && !item.body.trim().is_empty() {
        text.push_str("\n\n");
        text.push_str(&item.body);
    }
    let mut out = vec![document(Part::Item, text)];
    out.extend(
        comments
            .iter()
            .filter(|comment| comment_indexed(item.role, comment, factory))
            .map(|comment| document(Part::Comment(comment.id), comment.body.clone())),
    );
    out
}
