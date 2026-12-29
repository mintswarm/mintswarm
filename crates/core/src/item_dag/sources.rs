//! The source items a tracking item names (design #900, #1198): the rule `reconcile` applies to
//! the body of every full row it writes, before it adds the pairs to `mintswarm.item_sources`
//! through [`TrackedItems::add_sources`](super::TrackedItems::add_sources).
//!
//! A body's source references are the top-level findings of the neutraliser's
//! [`find`](source_ref::find) on the issue surface, over every source of the project whatever
//! its target, code and HTML comments included: a finding that lies inside an earlier one, such
//! as the reference in a link's text, is part of that reference and not counted.
//!
//! - **A `Source:` opener** is a line whose first non-blank character is plain text, not code (a
//!   fenced or indented block, or a code span) and not an HTML comment, and that opens with
//!   `Source:`. Its value is the rest of the line, trimmed, with one enclosing run of backticks
//!   stripped. It is a Source line when its value is exactly one source reference, and the
//!   Source line names that item.
//! - **With a `Source:` opener**, each Source line names its item, and no other reference names
//!   anything: an opener whose value is not one source reference names nothing, and still turns
//!   off the sole reference below.
//! - **Without one**, a body whose only source reference is one names that item, and a body with
//!   none, or two or more, names nothing.
//!
//! A named item is kept only when its repository is a source whose `target` is the project's
//! decision tracker, the tracker the item is on. A repository that is not a source never gives
//! a reference.

use std::collections::{BTreeSet, HashSet};
use std::ops::Range;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::markup::{self, Class};
use mintswarm_domain::project::{ProjectRecord, TrackerRole};
use mintswarm_domain::source_ref::{self, Finding, RepoLocator, SourceRefs, SourceRepo, Surface};

/// The text a `Source:` opener, and so a Source line, starts with.
const SOURCE_OPENER: &str = "Source:";

/// A source item a tracking item names: its repository, `owner/name` in ASCII lower case, and
/// its number.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceItem {
    repository: String,
    issue: IssueNumber,
}

impl SourceItem {
    /// The item `issue` of `repository`, which is folded to ASCII lower case.
    pub fn new(repository: &str, issue: IssueNumber) -> Self {
        Self {
            repository: repository.to_ascii_lowercase(),
            issue,
        }
    }

    /// The repository, `owner/name` in ASCII lower case.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// The issue or pull request number.
    pub fn issue(&self) -> &IssueNumber {
        &self.issue
    }
}

/// A project's source trackers on GitHub: every source, which counts a body's references, and
/// those whose `target` is the decision tracker, whose items a body may name.
#[derive(Clone, Debug, Default)]
pub struct ProjectSources {
    refs: SourceRefs,
    targeted: HashSet<RepoLocator>,
}

impl ProjectSources {
    /// The sources `sources`, each with whether its `target` is the decision tracker. Fork
    /// lists stay empty: they matter only on the commit and squash surfaces.
    pub fn new(sources: Vec<(RepoLocator, bool)>) -> Self {
        let targeted = sources
            .iter()
            .filter(|(_, targeted)| *targeted)
            .map(|(locator, _)| locator.clone())
            .collect();
        let refs = SourceRefs::new(
            sources
                .into_iter()
                .map(|(locator, _)| SourceRepo {
                    locator,
                    forks: Vec::new(),
                })
                .collect(),
        );
        Self { refs, targeted }
    }

    /// The source trackers of `project` on GitHub, each targeting the decision tracker or not.
    /// A locator that does not parse is left out, with a warning.
    pub fn of(project: &ProjectRecord) -> Self {
        let decision = project.decision_tracker();
        let sources = project
            .trackers()
            .iter()
            .filter(|tracker| tracker.role == TrackerRole::Source && tracker.kind == Host::Github)
            .filter_map(|tracker| match RepoLocator::parse(&tracker.locator) {
                Ok(locator) => Some((locator, tracker.target.as_ref() == Some(decision))),
                Err(error) => {
                    tracing::warn!(
                        project = %project.id().0,
                        tracker = tracker.tracker_key.as_str(),
                        %error,
                        "a source tracker's locator is not owner/name, so its references are not read"
                    );
                    None
                }
            })
            .collect();
        Self::new(sources)
    }

    /// Whether the project has no source tracker.
    pub fn is_empty(&self) -> bool {
        self.refs.sources().is_empty()
    }
}

/// The source items `body`, on the tracking tracker `landing`, names by the rule in the module
/// documentation, kept only when their source targets the decision tracker.
pub fn named_sources(
    body: &str,
    landing: &RepoLocator,
    sources: &ProjectSources,
) -> BTreeSet<SourceItem> {
    if sources.is_empty() {
        return BTreeSet::new();
    }
    let references = top_level(source_ref::find(
        body,
        Surface::IssueText,
        landing,
        &sources.refs,
    ));
    let openers = source_openers(body);
    let named: Vec<&Finding> = if openers.is_empty() {
        match references.as_slice() {
            [only] => vec![only],
            _ => Vec::new(),
        }
    } else {
        // Each opener whose value is exactly one reference is a Source line naming it.
        openers
            .iter()
            .filter_map(|value| references.iter().find(|found| found.range == *value))
            .collect()
    };
    named
        .into_iter()
        .filter(|found| sources.targeted.contains(&found.item.repository))
        .map(|found| {
            SourceItem::new(
                &found.item.repository.to_string(),
                IssueNumber(found.item.number),
            )
        })
        .collect()
}

/// The findings not inside an earlier finding, in text order.
fn top_level(findings: Vec<Finding>) -> Vec<Finding> {
    let mut top: Vec<Finding> = Vec::new();
    for found in findings {
        if top
            .last()
            .is_some_and(|last| found.range.start < last.range.end)
        {
            continue;
        }
        top.push(found);
    }
    top
}

/// The byte range of the value of each `Source:` opener of `body`, in text order.
fn source_openers(body: &str) -> Vec<Range<usize>> {
    let classes = markup::classify(body);
    let mut values = Vec::new();
    let mut start = 0;
    for line in body.split_inclusive('\n') {
        let at = start;
        start += line.len();
        let content = line.trim_end_matches(['\n', '\r']);
        let blank = content.len() - content.trim_start_matches([' ', '\t']).len();
        let opening = at + blank;
        if !content[blank..].starts_with(SOURCE_OPENER) || !is_text(&classes, opening) {
            continue;
        }
        values.push(value_range(
            content,
            at,
            blank + SOURCE_OPENER.len()..content.len(),
        ));
    }
    values
}

/// Whether the byte at `at` is plain text, or text whose code-span status is unsettled.
fn is_text(classes: &[(Range<usize>, Class)], at: usize) -> bool {
    classes
        .iter()
        .find(|(range, _)| range.contains(&at))
        .is_some_and(|(_, class)| matches!(class, Class::Text | Class::Unsettled))
}

/// The value in `within` of the line `content` that starts at byte `at` of the body: trimmed,
/// with one enclosing run of backticks stripped and trimmed again.
fn value_range(content: &str, at: usize, within: Range<usize>) -> Range<usize> {
    let mut range = trimmed(content, within);
    let text = &content[range.clone()];
    let ticks = text.len() - text.trim_start_matches('`').len();
    if ticks > 0 && text.len() > 2 * ticks {
        let inner = &text[ticks..text.len() - ticks];
        if text.ends_with(&"`".repeat(ticks)) && !inner.starts_with('`') && !inner.ends_with('`') {
            range = trimmed(content, range.start + ticks..range.end - ticks);
        }
    }
    at + range.start..at + range.end
}

/// `range` of `content` without its leading and trailing whitespace.
fn trimmed(content: &str, range: Range<usize>) -> Range<usize> {
    let text = &content[range.clone()];
    let start = range.start + (text.len() - text.trim_start().len());
    let end = range.end - (text.len() - text.trim_end().len());
    start..end.max(start)
}
