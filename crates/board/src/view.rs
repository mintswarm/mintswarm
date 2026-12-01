//! The `/api/board` response: [`BoardView`] with its [`ItemView`]s and [`PrView`]s, and the
//! allowlists that keep anything but short, plain names out of it.
//!
//! Every key is snake_case and every field is always written, an absent value as `null`. Times
//! are `YYYY-MM-DDTHH:MM:SSZ`.

use serde::Serialize;

use mintswarm_domain::short_title::sanitise;
use mintswarm_github::{PullState, PullSummary};

use crate::events::Event;

/// The version of the response's shape.
pub const VERSION: u32 = 1;

/// The longest component name passed through, in characters.
pub const COMPONENT_MAX: usize = 40;

/// The label prefix that names a component.
pub const COMPONENT_PREFIX: &str = "component:";

/// The whole response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BoardView {
    /// Always [`VERSION`].
    pub version: u32,
    /// When the view last changed, or was confirmed by a poll.
    pub generated_at: String,
    /// The seconds between polls.
    pub poll_secs: u64,
    /// How many pull requests have been merged, all time; `null` until first counted.
    pub merged_prs: Option<u64>,
    /// How many pull requests are open now, drafts included; `null` before the first read.
    pub open_prs: Option<u64>,
    /// The items, by number.
    pub items: Vec<ItemView>,
    /// The latest events, oldest first.
    pub events: Vec<Event>,
}

/// One work item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ItemView {
    /// The issue number.
    pub number: u64,
    /// The display name: the `msw-short-title` value sanitised, or the cut title ([`short_title`]).
    pub short_title: Option<String>,
    /// The `msw-state` value as stored.
    pub state: Option<String>,
    /// The names of its `component:` labels that pass [`component_names`], sorted.
    pub components: Vec<String>,
    /// Whether a person, not a bot, is assigned.
    pub waiting_on_human: bool,
    /// Its parent in the board's repository.
    pub parent: Option<u64>,
    /// Its open blockers in the board's repository, sorted.
    pub blocked_by: Vec<u64>,
    /// Its pull request.
    pub pr: Option<PrView>,
    /// Its sub-issues, counted; `None` when it has none.
    pub children: Option<Children>,
    /// The hand-offs to a person seen since start; `null` when the item was first seen past
    /// `queued` or `blocked`.
    pub legs: Option<u32>,
    /// When the issue was last updated on the tracker.
    pub updated_at: String,
}

/// An item's pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PrView {
    /// The pull request number.
    pub number: u64,
    /// Its state.
    pub state: PrState,
    /// How many reviews were submitted on it.
    pub review_rounds: u64,
    /// When it was merged.
    pub merged_at: Option<String>,
    /// Its head commit's checks, while it is open and once they have been read.
    pub checks: Option<Checks>,
    /// Whether it conflicts with its base: GitHub's `mergeable` is `false`. False while it is
    /// closed, before it is read, and while GitHub is still computing it.
    pub conflicting: bool,
}

/// An item's sub-issues, counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Children {
    /// How many there are.
    pub total: u64,
    /// How many are closed.
    pub done: u64,
}

/// The latest check run of each name on a pull request's head commit, counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Checks {
    /// How many there are.
    pub total: u64,
    /// How many have completed, whatever their conclusion.
    pub completed: u64,
    /// How many completed as a failure: `failure`, `timed_out`, `cancelled`, `action_required`
    /// or `startup_failure`.
    pub failed: u64,
}

impl Checks {
    /// Whether every check completed and none failed.
    pub fn passed(&self) -> bool {
        self.total > 0 && self.completed == self.total && self.failed == 0
    }
}

/// A pull request's state on the board. A draft is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    /// Open, draft or not.
    Open,
    /// Closed without a merge.
    Closed,
    /// Merged.
    Merged,
}

/// `merged` when the pull request has a `merged_at`, otherwise `closed` or `open`.
pub fn pr_state(pull: &PullSummary) -> PrState {
    if pull.merged_at.is_some() {
        PrState::Merged
    } else if pull.state == PullState::Closed {
        PrState::Closed
    } else {
        PrState::Open
    }
}

/// The name the board shows: `field` (the `msw-short-title` value) sanitised, or, when it is
/// absent or sanitises to nothing, `cut_title`, the issue's title as the adapter cut it (#984).
/// `None` only when both are empty.
pub fn short_title(field: Option<&str>, cut_title: &str) -> Option<String> {
    let name = field.map(sanitise).filter(|name| !name.is_empty());
    name.or_else(|| (!cut_title.is_empty()).then(|| cut_title.to_owned()))
}

/// The names of the `component:` labels among `labels` that are 1 to [`COMPONENT_MAX`] of
/// `[A-Za-z0-9._-]`, sorted and without duplicates.
pub fn component_names(labels: &[String]) -> Vec<String> {
    let mut names = labels
        .iter()
        .filter_map(|label| label.strip_prefix(COMPONENT_PREFIX))
        .filter(|name| {
            (1..=COMPONENT_MAX).contains(&name.len())
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::ids::PrNumber;
    use mintswarm_domain::vcs::BranchName;

    use super::*;

    #[test]
    fn short_title_prefers_the_sanitised_field() {
        assert_eq!(
            short_title(Some("Board service"), "cut"),
            Some("Board service".into())
        );
        assert_eq!(
            short_title(Some("  Börd: service "), "cut"),
            Some("B rd service".into())
        );
        assert_eq!(
            short_title(Some("A much longer name than fits"), "cut"),
            Some("A much longer name than".into())
        );
    }

    #[test]
    fn short_title_falls_back_to_the_cut_title() {
        assert_eq!(
            short_title(None, "blob store in the plane"),
            Some("blob store in the plane".into())
        );
        assert_eq!(short_title(Some(""), "cut title"), Some("cut title".into()));
        assert_eq!(
            short_title(Some("¿¡ ?"), "cut title"),
            Some("cut title".into())
        );
        assert_eq!(short_title(None, ""), None);
    }

    #[test]
    fn component_names_keep_valid_component_labels() {
        let labels = [
            "component:core",
            "component:docs",
            "component:core",
            "mintswarm",
            "component:bad name!",
            "component:",
            "component:a.b_c-1",
        ]
        .map(String::from);
        assert_eq!(component_names(&labels), ["a.b_c-1", "core", "docs"]);
        let long = format!("component:{}", "x".repeat(41));
        assert!(component_names(&[long]).is_empty());
        let longest = format!("component:{}", "x".repeat(40));
        assert_eq!(component_names(&[longest]).len(), 1);
    }

    fn pull(state: PullState, draft: bool, merged: bool) -> PullSummary {
        PullSummary {
            number: PrNumber(5),
            head: BranchName("feat/1-x".into()),
            head_sha: "a".repeat(40),
            state,
            draft,
            merged_at: merged.then(|| "2027-01-01T00:00:00Z".into()),
            closed_at: None,
            updated_at: "2027-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn pr_state_reads_open_closed_and_merged() {
        assert_eq!(
            pr_state(&pull(PullState::Open, false, false)),
            PrState::Open
        );
        assert_eq!(pr_state(&pull(PullState::Open, true, false)), PrState::Open);
        assert_eq!(
            pr_state(&pull(PullState::Closed, false, false)),
            PrState::Closed
        );
        assert_eq!(
            pr_state(&pull(PullState::Closed, false, true)),
            PrState::Merged
        );
    }
}
