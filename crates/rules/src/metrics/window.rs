//! A report's window and grouping, and where each figure's contributions are attributed.
//!
//! - A [`Window`] is `FROM..TO`, two UTC dates written `YYYY-MM-DD`, half-open: an instant on
//!   FROM's day counts, one on TO's day does not. FROM comes before TO, and TO is no later
//!   than [`LAST_DAY`], the last day whose midnight Unix nanoseconds still fit a fact's `u64`.
//! - A report is [`By`] item, stage or ISO 8601 week in UTC, written `YYYY-Www`; a week belongs
//!   to the year of its Thursday, so 2027-01-01 is in `2026-W53`.
//! - An [`Attribution`] names the fact whose instant places a contribution: a landed item counts
//!   in the window of its landing, a decision or an intervention in the window it was taken,
//!   tokens and rounds in the window the run ended, a tool call in the window it ended, a
//!   merged PR in the window of its merge, a confidence score in the window it was scored, and
//!   a tree of items in the window its last item landed, an instant the contribution carries.

use std::fmt;
use std::str::FromStr;

use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, FactKind};
use mintswarm_domain::time::{civil_from_days, days_from_civil};

const NANOS_PER_DAY: u64 = 86_400 * 1_000_000_000;

/// The latest TO a window takes, as days after 1970-01-01: 2554-07-21, the last day whose
/// midnight is a `u64` of Unix nanoseconds.
pub const LAST_DAY: u64 = u64::MAX / NANOS_PER_DAY;

/// Text that does not read as what it was meant to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// What the text was meant to be, such as `window FROM..TO`.
    pub expected: &'static str,
    pub text: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` is not a {}", self.text, self.expected)
    }
}

impl std::error::Error for ParseError {}

/// A half-open range of UTC days.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// The first day in, as days after 1970-01-01.
    from: u64,
    /// The first day out.
    to: u64,
}

impl Window {
    /// Whether the instant `nanos`, in Unix nanoseconds, lies in the window.
    pub fn contains(&self, nanos: u64) -> bool {
        (self.from..self.to).contains(&(nanos / NANOS_PER_DAY))
    }
}

impl FromStr for Window {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = || ParseError {
            expected: "window FROM..TO of two dates YYYY-MM-DD, FROM before TO, TO by 2554-07-21",
            text: text.to_owned(),
        };
        let (from, to) = text.split_once("..").ok_or_else(error)?;
        let (from, to) = (day(from).ok_or_else(error)?, day(to).ok_or_else(error)?);
        if from >= to || to > LAST_DAY {
            return Err(error());
        }
        Ok(Window { from, to })
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", date(self.from), date(self.to))
    }
}

/// The days after 1970-01-01 of a `YYYY-MM-DD` date.
fn day(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u64> {
        let part = &text[range];
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?)
}

/// The day `days` after 1970-01-01 as `YYYY-MM-DD`.
fn date(days: u64) -> String {
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// How a report groups its figures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Item,
    Stage,
    Week,
}

impl By {
    /// The grouping as the command line writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            By::Item => "item",
            By::Stage => "stage",
            By::Week => "week",
        }
    }
}

impl FromStr for By {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        [By::Item, By::Stage, By::Week]
            .into_iter()
            .find(|by| by.as_str() == text)
            .ok_or_else(|| ParseError {
                expected: "grouping item, stage or week",
                text: text.to_owned(),
            })
    }
}

/// One group of a report.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    /// Every figure of the window, as a report by stage has it.
    All,
    /// An ISO week: its year and number.
    Week(u64, u64),
    Item(ItemKey),
}

impl Group {
    /// The group of a contribution from `fact`, attributed at `at`, in a report `by`.
    pub fn of(by: By, fact: &Fact, at: u64) -> Self {
        match by {
            By::Item => Group::Item(fact.item().key().clone()),
            By::Stage => Group::All,
            By::Week => {
                let (year, week) = iso_week(at);
                Group::Week(year, week)
            }
        }
    }
}

impl fmt::Display for Group {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Group::All => f.write_str("all"),
            Group::Week(year, week) => write!(f, "{year:04}-W{week:02}"),
            Group::Item(key) => write!(f, "{key}"),
        }
    }
}

/// The ISO 8601 year and week of the instant `nanos`, in UTC.
pub fn iso_week(nanos: u64) -> (u64, u64) {
    let days = nanos / NANOS_PER_DAY;
    // 1970-01-01 was a Thursday: weekday 0 is Monday.
    let weekday = (days + 3) % 7;
    let thursday = (days + 3).saturating_sub(weekday);
    let (year, _, _) = civil_from_days(thursday);
    let first = days_from_civil(year, 1, 1).unwrap_or(0);
    (year, (thursday - first) / 7 + 1)
}

/// The fact whose instant places a contribution in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attribution {
    /// The item's root, at its end: the landing.
    Landing,
    /// A `decision_taken` or an `intervention`, at its time.
    Taken,
    /// A stage run, at its end.
    RunEnd,
    /// A tool call, at its own end.
    CallEnd,
    /// A `pr_merged`, at its time.
    Merge,
    /// A `confidence_scored`, at its time.
    Scored,
    /// A tree's root item, at the instant its contribution carries: the last landing in the
    /// tree. Without one, the root's end.
    TreeLanding,
}

impl Attribution {
    /// The instant `fact` is attributed at, or `None` when the rule does not read its kind.
    pub fn instant(self, fact: &Fact) -> Option<u64> {
        let kinds: &[FactKind] = match self {
            Attribution::Landing => &[FactKind::ItemRoot],
            Attribution::Taken => &[FactKind::DecisionTaken, FactKind::Intervention],
            Attribution::RunEnd => &[FactKind::StageRun],
            Attribution::CallEnd => &[FactKind::ToolCall],
            Attribution::Merge => &[FactKind::PrMerged],
            Attribution::Scored => &[FactKind::ConfidenceScored],
            Attribution::TreeLanding => &[FactKind::ItemRoot],
        };
        kinds.contains(&fact.kind()).then(|| fact.instant())
    }
}
