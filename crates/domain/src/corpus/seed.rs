//! The tracker seed's rules, design #848 §10: which rows a planning stage's seed holds, in what
//! order, and how its table is written.
//!
//! [`select_seed`] takes the issue's facts, the edges and neighbour lists the caller derives
//! from the corpus, and the search hits, and looks each candidate up through the caller's
//! lookup. It takes rows in this order until [`SEED_ROWS`], with no item twice and never the
//! issue itself:
//!
//! 1. references, in any state: the parent, the sub-issues, the blocked-by items and the
//!    blocking items, each by number, then the mentions [`references`] finds in the title, the
//!    body when its author is trusted, and each comment [`comment_indexed`] admits, in order of
//!    first appearance (a mention in text whose code-span status GitHub's pairing leaves open
//!    counts; only known code and HTML comments are skipped);
//! 2. structural neighbours, open only: the parent's other children, then the milestone's items,
//!    each by number;
//! 3. search hits, open only, in the order given.
//!
//! [`Seed::left_out`] counts the candidates of steps 1 and 2 that did not fit. [`render_seed`]
//! writes the table and its closing line.

use std::collections::HashSet;
use std::fmt;

use crate::hosting::Host;
use crate::ids::{IssueNumber, TrackerKey};
use crate::project::Tracker;
use crate::source_ref::{Item, RepoLocator, references};

use super::document::{
    CommentFacts, FactoryLogins, ItemFacts, ItemState, ItemType, Marks, comment_indexed,
};

/// The most rows a seed holds.
pub const SEED_ROWS: usize = 20;

/// An item of one of the project's trackers.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemKey {
    /// The tracker the item is on.
    pub tracker_key: TrackerKey,
    /// The item's number on that tracker.
    pub number: IssueNumber,
}

/// What a reference names: an item of a project tracker, or one outside them all.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// An item of a project tracker.
    Corpus(ItemKey),
    /// An item of a repository that is no project tracker: not in the corpus.
    Outside(Item),
}

/// The facts a seed row shows of an item the corpus holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowFacts {
    /// The item's type; `None` when it has none.
    pub item_type: Option<ItemType>,
    /// The item's state.
    pub state: ItemState,
    /// The item's marks.
    pub marks: Marks,
    /// The item's title.
    pub title: String,
}

/// One seed row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The item.
    pub target: Target,
    /// Its facts; `None` when the corpus does not hold it.
    pub facts: Option<RowFacts>,
}

/// A tracker seed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seed {
    /// The rows, in order.
    pub rows: Vec<Row>,
    /// The reference and neighbour candidates that did not fit.
    pub left_out: usize,
    /// Whether the project has more than one tracker, so rows name theirs.
    pub multi_tracker: bool,
}

/// What a seed is selected from.
#[derive(Clone, Debug)]
pub struct SeedInput<'a> {
    /// The issue's facts.
    pub item: &'a ItemFacts,
    /// The issue's comments, in creation order.
    pub comments: &'a [CommentFacts],
    /// The factory's logins on the issue's tracker.
    pub factory: &'a FactoryLogins,
    /// The project's trackers.
    pub trackers: &'a [Tracker],
    /// The issue's sub-issues.
    pub sub_issues: Vec<ItemKey>,
    /// The items the issue blocks.
    pub blocking: Vec<ItemKey>,
    /// The parent's children, the issue may be among them.
    pub siblings: Vec<ItemKey>,
    /// The items of the issue's milestone.
    pub milestone: Vec<ItemKey>,
    /// The search hits, best first.
    pub search: Vec<ItemKey>,
}

/// Why a seed cannot be selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeedError {
    /// The issue's tracker is not a GitHub tracker of the project with a readable locator, so
    /// its bare numbers have no repository.
    HomeTracker(TrackerKey),
}

impl fmt::Display for SeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SeedError::HomeTracker(key) => {
                write!(f, "tracker {key} is not a GitHub tracker of the project")
            }
        }
    }
}

impl std::error::Error for SeedError {}

/// The project's GitHub trackers by repository.
struct TrackerIndex {
    trackers: Vec<(RepoLocator, TrackerKey)>,
}

impl TrackerIndex {
    fn new(trackers: &[Tracker]) -> Self {
        let trackers = trackers
            .iter()
            .filter(|tracker| tracker.kind == Host::Github)
            .filter_map(|tracker| {
                let locator = RepoLocator::parse(&tracker.locator).ok()?;
                Some((locator, tracker.tracker_key.clone()))
            })
            .collect();
        TrackerIndex { trackers }
    }

    /// The repository of the tracker `key`.
    fn locator(&self, key: &TrackerKey) -> Option<&RepoLocator> {
        self.trackers
            .iter()
            .find(|(_, tracker_key)| tracker_key == key)
            .map(|(locator, _)| locator)
    }

    /// What `item` names: the project tracker whose locator is its repository, ASCII case
    /// aside, or nothing in the corpus.
    fn resolve(&self, item: &Item) -> Target {
        match self
            .trackers
            .iter()
            .find(|(locator, _)| *locator == item.repository)
        {
            Some((_, tracker_key)) => Target::Corpus(ItemKey {
                tracker_key: tracker_key.clone(),
                number: IssueNumber(item.number),
            }),
            None => Target::Outside(item.clone()),
        }
    }
}

/// `keys` ordered by number, then by tracker.
fn by_number(keys: &[ItemKey]) -> Vec<ItemKey> {
    let mut keys = keys.to_vec();
    keys.sort_by(|a, b| {
        a.number
            .0
            .cmp(&b.number.0)
            .then_with(|| a.tracker_key.cmp(&b.tracker_key))
    });
    keys
}

/// The seed of `input.item`, by the rules of the module documentation; `lookup` gives the facts
/// of an item the corpus holds.
pub fn select_seed(
    input: &SeedInput<'_>,
    lookup: impl Fn(&ItemKey) -> Option<RowFacts>,
) -> Result<Seed, SeedError> {
    let index = TrackerIndex::new(input.trackers);
    let item = input.item;
    let home = index
        .locator(&item.tracker_key)
        .ok_or_else(|| SeedError::HomeTracker(item.tracker_key.clone()))?
        .clone();
    let own = |number: &IssueNumber| ItemKey {
        tracker_key: item.tracker_key.clone(),
        number: number.clone(),
    };

    let mut seen: HashSet<Target> = HashSet::new();
    seen.insert(Target::Corpus(own(&item.number)));

    // Step 1: references, in any state.
    let mut targets: Vec<Target> = Vec::new();
    targets.extend(item.parent.iter().map(|n| Target::Corpus(own(n))));
    targets.extend(by_number(&input.sub_issues).into_iter().map(Target::Corpus));
    let blocked_by: Vec<ItemKey> = item.blocked_by.iter().map(own).collect();
    targets.extend(by_number(&blocked_by).into_iter().map(Target::Corpus));
    targets.extend(by_number(&input.blocking).into_iter().map(Target::Corpus));
    let mut texts: Vec<&str> = vec![&item.title];
    if item.author_trusted {
        texts.push(&item.body);
    }
    texts.extend(
        input
            .comments
            .iter()
            .filter(|comment| comment_indexed(item.role, comment, input.factory))
            .map(|comment| comment.body.as_str()),
    );
    for text in texts {
        targets.extend(
            references(text, &home)
                .iter()
                .map(|reference| index.resolve(&reference.item)),
        );
    }
    let mut candidates: Vec<Row> = Vec::new();
    for target in targets {
        if seen.insert(target.clone()) {
            let facts = match &target {
                Target::Corpus(key) => lookup(key),
                Target::Outside(_) => None,
            };
            candidates.push(Row { target, facts });
        }
    }

    // Step 2: structural neighbours, open only.
    let open = |keys: &[ItemKey], seen: &mut HashSet<Target>, out: &mut Vec<Row>| {
        for key in keys {
            let target = Target::Corpus(key.clone());
            if seen.contains(&target) {
                continue;
            }
            if let Some(facts) = lookup(key).filter(|facts| facts.state == ItemState::Open) {
                seen.insert(target.clone());
                out.push(Row {
                    target,
                    facts: Some(facts),
                });
            }
        }
    };
    open(&by_number(&input.siblings), &mut seen, &mut candidates);
    open(&by_number(&input.milestone), &mut seen, &mut candidates);

    let left_out = candidates.len().saturating_sub(SEED_ROWS);
    candidates.truncate(SEED_ROWS);

    // Step 3: search hits, open only, never counted as left out.
    let mut hits = Vec::new();
    open(&input.search, &mut seen, &mut hits);
    let room = SEED_ROWS - candidates.len();
    candidates.extend(hits.into_iter().take(room));

    Ok(Seed {
        rows: candidates,
        left_out,
        multi_tracker: input.trackers.len() > 1,
    })
}

/// The seed's Markdown table and closing line: a header `| # | Type | State | Title |`, with a
/// leading `Tracker` column when the project has more than one tracker, one line per row, a
/// blank line and the closing line with [`Seed::left_out`].
///
/// A row the corpus holds shows its number, its type (or `none`) with a Decision's state and
/// followed by its other marks, its state and its title; a row outside the project's trackers
/// shows `owner/repo#N`. A row the corpus does not hold shows `-` as its type, `not in the
/// corpus` as its state and no title. Titles are escaped by `escape_cell`.
pub fn render_seed(seed: &Seed) -> String {
    let mut out = String::new();
    if seed.multi_tracker {
        out.push_str("| Tracker | # | Type | State | Title |\n");
        out.push_str("| --- | --- | --- | --- | --- |\n");
    } else {
        out.push_str("| # | Type | State | Title |\n");
        out.push_str("| --- | --- | --- | --- |\n");
    }
    for row in &seed.rows {
        let (tracker, number) = match &row.target {
            Target::Corpus(key) => (key.tracker_key.to_string(), key.number.0.to_string()),
            Target::Outside(item) => (
                "-".to_owned(),
                format!("{}#{}", item.repository, item.number),
            ),
        };
        let (item_type, state, title) = match &row.facts {
            Some(facts) => (
                type_cell(facts),
                facts.state.to_string(),
                escape_cell(&facts.title),
            ),
            None => (
                "-".to_owned(),
                "not in the corpus".to_owned(),
                String::new(),
            ),
        };
        if seed.multi_tracker {
            out.push_str(&format!("| {tracker} "));
        }
        out.push_str(&format!("| {number} | {item_type} | {state} | {title} |\n"));
    }
    out.push_str(&format!(
        "\nRows left out: {}; run msw-tracker search or msw-tracker view N to see them.\n",
        seed.left_out
    ));
    out
}

/// The type cell: the type name or `none`, a Decision's state in brackets when readable, then
/// each other mark after a comma. The decision mark is set exactly on a Decision, so it shows as
/// the state next to the type rather than as the type a second time.
fn type_cell(facts: &RowFacts) -> String {
    let mut cell = facts
        .item_type
        .map_or_else(|| "none".to_owned(), |item_type| item_type.to_string());
    if let Some(Some(state)) = facts.marks.decision {
        cell.push_str(&format!(" ({state})"));
    }
    if facts.marks.ungroomed {
        cell.push_str(", ungroomed");
    }
    if facts.marks.source {
        cell.push_str(", source");
    }
    cell
}

/// `text` as one Markdown table cell: each backslash doubled, each `|` escaped, and each CRLF,
/// CR or LF folded into one space.
fn escape_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push(' ');
            }
            '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}
