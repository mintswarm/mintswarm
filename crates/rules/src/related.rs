//! The relation stop rule: a `duplicate` or `contradicts` row of an artefact's related list stops
//! the item at its first approval unless a `must_decide` question names its item.
//!
//! The plan floor reports each finding as a `blocking-questions` reason, the decomposition floor
//! under its `related-questions` rule and `tool related check` bare; all three word it as
//! [`unquestioned`] does, and `.mintswarm/dogfood/plan-approval/floor.py`'s `related_reasons`
//! words it the same way.
//!
//! A question names an item when the item occurs in the question's text exactly as the row
//! writes it, with no ASCII letter, digit, `_`, `-`, `.` or `/` just before it and no ASCII
//! letter, digit or `_` just after it: `#12` is named by `about #12?` and `(#12)`, never by
//! `#123`, `#12x` or `owner/repo#12`. An empty item is never named.
//!
//! The relation write's link planner, which `tool related write` runs between its reads and its
//! writes, is here too:
//!
//! - [`place`] puts a row's item on the home repository, a source tracker or another tracker;
//! - [`plan`] turns an artefact's `depends_on` and `blocks` rows and a decomposition's `existing`
//!   children into the [`Link`]s to write and the rows skipped, each with its [`Skip`];
//! - [`compare`] holds the planned links to the links read, so only the missing ones are
//!   written, and a child that already has another parent is never reparented.

use std::collections::BTreeMap;

use mintswarm_domain::source_ref::RepoLocator;
use mintswarm_domain::{RelatedItem, Relation};

use crate::py::flat;

/// Whether `relation` stops the item at its first approval: `duplicate` and `contradicts`.
pub fn is_stop(relation: Relation) -> bool {
    matches!(relation, Relation::Duplicate | Relation::Contradicts)
}

/// Whether `c` may not come just before a named item.
fn joins_before(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')
}

/// Whether `c` may not come just after a named item.
fn joins_after(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether `question` names `item`, as the module doc describes.
pub fn names_item(question: &str, item: &str) -> bool {
    if item.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(found) = question.get(from..).and_then(|rest| rest.find(item)) {
        let at = from + found;
        let end = at + item.len();
        let before = question[..at].chars().next_back();
        let after = question[end..].chars().next();
        if !before.is_some_and(joins_before) && !after.is_some_and(joins_after) {
            return true;
        }
        from = at + question[at..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// The findings of `rows` against the texts of the artefact's `must_decide` questions: one per
/// `duplicate` or `contradicts` row that no question names, in the list's order, worded
/// `<relation> <item>: no must_decide question names it` with the item on one line.
pub fn unquestioned(rows: &[RelatedItem], must_decide: &[&str]) -> Vec<String> {
    rows.iter()
        .filter(|row| is_stop(row.relation))
        .filter(|row| {
            !must_decide
                .iter()
                .any(|question| names_item(question, &row.item))
        })
        .map(|row| {
            format!(
                "{} {}: no must_decide question names it",
                row.relation.as_str(),
                flat(&row.item)
            )
        })
        .collect()
}

/// Where a related row's item is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Issue `N` of the home repository, the item's own: `#N`, or `owner/repo#N` naming the
    /// home repository in any ASCII case.
    Home(u64),
    /// An item on one of the project's source trackers, which the factory never writes to.
    Source,
    /// An item on a repository that is neither the home one nor a source tracker.
    Other,
    /// Not `#N` or `owner/repo#N` with a positive `N`.
    Unreadable,
}

/// Where `item`, written `#N` or `owner/repo#N`, is, given the `home` repository and the
/// `sources`, the locators of the project's source trackers. `N` is ASCII digits without a
/// leading zero.
pub fn place(item: &str, home: &RepoLocator, sources: &[RepoLocator]) -> Place {
    let Some((repo, digits)) = item.rsplit_once('#') else {
        return Place::Unreadable;
    };
    let plain = !digits.is_empty()
        && !digits.starts_with('0')
        && digits.bytes().all(|byte| byte.is_ascii_digit());
    let Some(number) = digits.parse::<u64>().ok().filter(|_| plain) else {
        return Place::Unreadable;
    };
    if repo.is_empty() {
        return Place::Home(number);
    }
    let Ok(locator) = RepoLocator::parse(repo) else {
        return Place::Unreadable;
    };
    if &locator == home {
        Place::Home(number)
    } else if sources.contains(&locator) {
        Place::Source
    } else {
        Place::Other
    }
}

/// A link of the home repository the relation write records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Link {
    /// `issue` is blocked by `blocker`.
    BlockedBy {
        /// The blocked issue, which the link is written on.
        issue: u64,
        /// The issue that blocks it.
        blocker: u64,
    },
    /// `child` is a sub-issue of `parent`.
    SubIssue {
        /// The parent, which the link is written on.
        parent: u64,
        /// The sub-issue.
        child: u64,
    },
}

impl Link {
    /// The issue the link is written on: the blocked issue, or the parent.
    pub fn on(self) -> u64 {
        match self {
            Link::BlockedBy { issue, .. } => issue,
            Link::SubIssue { parent, .. } => parent,
        }
    }

    /// The issue at the link's other end: the blocker, or the sub-issue.
    pub fn target(self) -> u64 {
        match self {
            Link::BlockedBy { blocker, .. } => blocker,
            Link::SubIssue { child, .. } => child,
        }
    }
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Link::BlockedBy { issue, blocker } => write!(f, "#{issue} blocked by #{blocker}"),
            Link::SubIssue { parent, child } => write!(f, "#{child} sub-issue of #{parent}"),
        }
    }
}

/// Why a row or a link is not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// The item is on a source tracker, which the factory never writes to.
    SourceTracker,
    /// The item is on a repository that is neither the home one nor a source tracker.
    OtherTracker,
    /// The item is the artefact's own item.
    ItemItself,
    /// The item is not `#N` or `owner/repo#N`.
    Unreadable,
    /// The existing child already has this parent, another issue, so it is never reparented.
    HasParent(u64),
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Skip::SourceTracker => f.write_str("on a source tracker"),
            Skip::OtherTracker => f.write_str("on another tracker"),
            Skip::ItemItself => f.write_str("the item itself"),
            Skip::Unreadable => f.write_str("not #N or owner/repo#N"),
            Skip::HasParent(parent) => write!(f, "has parent #{parent}"),
        }
    }
}

/// A row [`plan`] does not turn into a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    /// The row's relation.
    pub relation: Relation,
    /// The row's item, as written.
    pub item: String,
    /// Why it is skipped.
    pub skip: Skip,
}

/// The links an approved artefact asks for, and the rows that ask for none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkPlan {
    /// The links, in row order, then the sub-issues in the children's order; each once.
    pub links: Vec<Link>,
    /// The `depends_on` and `blocks` rows skipped, in row order.
    pub skipped: Vec<Skipped>,
}

/// The links of `item`, the home repository's issue the artefact is about, from its `rows` and
/// a decomposition's `existing` children:
///
/// - a `depends_on` row on the home repository is `item` blocked by the row's issue;
/// - a `blocks` row on the home repository is the row's issue blocked by `item`;
/// - an existing child is a sub-issue candidate of `item`, which [`compare`] drops when the
///   child has another parent.
///
/// A `depends_on` or `blocks` row on a source tracker, on another tracker, naming `item` or
/// unreadable is skipped with its reason; rows of the other relations are not links and are
/// left out, and a link two rows ask for is planned once. An existing child that is `item` is
/// left out.
pub fn plan(
    rows: &[RelatedItem],
    existing: &[u64],
    item: u64,
    home: &RepoLocator,
    sources: &[RepoLocator],
) -> LinkPlan {
    let mut planned = LinkPlan::default();
    let add = |links: &mut Vec<Link>, link: Link| {
        if !links.contains(&link) {
            links.push(link);
        }
    };
    for row in rows {
        if !matches!(row.relation, Relation::DependsOn | Relation::Blocks) {
            continue;
        }
        let skip = match place(&row.item, home, sources) {
            Place::Home(number) if number == item => Skip::ItemItself,
            Place::Home(number) => {
                let link = if row.relation == Relation::DependsOn {
                    Link::BlockedBy {
                        issue: item,
                        blocker: number,
                    }
                } else {
                    Link::BlockedBy {
                        issue: number,
                        blocker: item,
                    }
                };
                add(&mut planned.links, link);
                continue;
            }
            Place::Source => Skip::SourceTracker,
            Place::Other => Skip::OtherTracker,
            Place::Unreadable => Skip::Unreadable,
        };
        planned.skipped.push(Skipped {
            relation: row.relation,
            item: row.item.clone(),
            skip,
        });
    }
    for &child in existing {
        if child != item {
            add(
                &mut planned.links,
                Link::SubIssue {
                    parent: item,
                    child,
                },
            );
        }
    }
    planned
}

/// The links read from the tracker before any write: each blocked issue's blockers on the home
/// repository, and each existing child's parent, `None` for a child without one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinksRead {
    /// The home repository's blockers of each issue read.
    pub blocked_by: BTreeMap<u64, Vec<u64>>,
    /// The parent of each child read.
    pub parents: BTreeMap<u64, Option<u64>>,
}

/// What [`compare`] found for a planned link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// The link is missing, so it is written.
    Missing,
    /// The link is already there, so nothing is written.
    Present,
    /// The link is not written, for this reason.
    Skipped(Skip),
}

/// Each of `links` with its state against `read`: a blocker already listed, or a child whose
/// parent is the planned one, is [`LinkState::Present`]; a child with another parent is
/// skipped as [`Skip::HasParent`]; anything else, including an issue or a child `read` holds
/// nothing for, is [`LinkState::Missing`].
pub fn compare(links: &[Link], read: &LinksRead) -> Vec<(Link, LinkState)> {
    links
        .iter()
        .map(|&link| {
            let state = match link {
                Link::BlockedBy { issue, blocker } => {
                    if read
                        .blocked_by
                        .get(&issue)
                        .is_some_and(|blockers| blockers.contains(&blocker))
                    {
                        LinkState::Present
                    } else {
                        LinkState::Missing
                    }
                }
                Link::SubIssue { parent, child } => match read.parents.get(&child) {
                    Some(Some(found)) if *found == parent => LinkState::Present,
                    Some(Some(other)) => LinkState::Skipped(Skip::HasParent(*other)),
                    Some(None) | None => LinkState::Missing,
                },
            };
            (link, state)
        })
        .collect()
}
