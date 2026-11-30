//! The `/api/board` response: [`BoardView`] with its [`ItemView`]s and [`PrView`]s, and the
//! allowlists that keep anything but short, plain names out of it.
//!
//! Every key is snake_case and every field is always written, an absent value as `null`. Times
//! are `YYYY-MM-DDTHH:MM:SSZ`.

use serde::Serialize;

use mintswarm_github::{PullState, PullSummary};

use crate::events::Event;

/// The version of the response's shape.
pub const VERSION: u32 = 1;

/// The longest short title passed through, in characters.
pub const SHORT_TITLE_MAX: usize = 24;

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
    /// The `msw-short-title` value, when it passes [`short_title`].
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

/// `value` when it is 2 or 3 words of ASCII letters and digits, separated by single spaces, of
/// at most [`SHORT_TITLE_MAX`] characters; otherwise `None`.
pub fn short_title(value: &str) -> Option<String> {
    let words = value.split(' ').collect::<Vec<_>>();
    let plain = words
        .iter()
        .all(|word| !word.is_empty() && word.bytes().all(|c| c.is_ascii_alphanumeric()));
    (plain && (2..=3).contains(&words.len()) && value.len() <= SHORT_TITLE_MAX)
        .then(|| value.to_owned())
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
    fn short_title_passes_two_or_three_plain_words() {
        assert_eq!(short_title("Board service"), Some("Board service".into()));
        assert_eq!(
            short_title("Board service v2"),
            Some("Board service v2".into())
        );
        assert_eq!(
            short_title("Abcdefghijk Abcdefghijkl"),
            Some("Abcdefghijk Abcdefghijkl".into())
        );
    }

    #[test]
    fn short_title_rejects_anything_else() {
        for value in [
            "Board",
            "Board  service",
            " Board service",
            "Board service ",
            "One two three four",
            "Abcdefghijkl Abcdefghijkl",
            "Board-service now",
            "Board\tservice",
            "Börd service",
            "",
        ] {
            assert_eq!(short_title(value), None, "{value:?}");
        }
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
