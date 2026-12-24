//! The data of a `steer` and a `review_result`, two data-only kinds of feedback. The proto
//! `SteerData` and `ReviewResultData` are the source of their generated schemas; these types read
//! the same keys, and `crates/proto/tests/feedback_kinds.rs` keeps the two in agreement.
//!
//! - A steer is a person's feedback, the artefact a human action outputs: the person's text,
//!   possibly spanning lines, and where, when and by whom it was given, shaped after
//!   [`records::Steer`](crate::records::Steer). Its via is [`records::SteerVia`], read unchanged;
//!   its kind is a [`SteerSource`], whose names are snake_case where
//!   [`records::SteerKind`](crate::records::SteerKind)'s are kebab-case.
//! - A review_result is a review's verdict, [`records::ReviewVerdict`] read unchanged, and the
//!   findings still open, each a [`Finding`] as a review round's frontmatter holds it. The verdict
//!   is the reviewer's, judged against `pipeline.clear`, and is not checked against the findings.
//!   `read_data` refuses a blank finding id and one given twice, as
//!   [`finding_ids_problem`](crate::review::finding_ids_problem) names them.

use serde::{Deserialize, Serialize};

use crate::records::{ReviewVerdict, SteerVia};
use crate::review::Finding;

/// The data of a `steer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteerData {
    /// The person's text, never empty and possibly spanning lines.
    pub text: String,
    /// Where the steer was given.
    pub kind: SteerSource,
    /// The steer's author, on one line.
    pub author: String,
    /// When it was given, on one line.
    pub time: String,
    /// When it was last edited, on one line; `None` when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    /// Its URL, on one line; `None` for an answer given in mintswarm, which has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Why it counts as a steer.
    pub via: SteerVia,
}

/// Where a steer was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerSource {
    /// A comment on an issue.
    IssueComment,
    /// A comment on a pull request.
    PrComment,
    /// A pull request review.
    Review,
    /// A comment in a pull request review.
    ReviewComment,
    /// An answer given in mintswarm: in the UI, the console or the CLI.
    Answer,
}

/// The data of a `review_result`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewResultData {
    /// The reviewer's verdict.
    pub verdict: ReviewVerdict,
    /// The findings still open, in the order the review lists them; empty when none is.
    pub findings: Vec<Finding>,
}
