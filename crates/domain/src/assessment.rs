//! The data keys of an assessment's and a landing document's frontmatter: the envelope, which
//! carries the judgement's confidence, band, hard triggers, decisive reason and doubts, and the
//! safety verdicts beside it, one or more per protected path, gate change of a plan or waived hard
//! trigger. The proto `AssessmentData` and `LandingData` are the source of the generated schemas;
//! these types read the same keys, and `crates/proto/tests/frontmatter.rs` keeps the two in
//! agreement.
//!
//! The envelope has a third holder: [`VerdictData`], the data of a `verdict`, the data-only kind
//! an assessing action outputs, which binds the same envelope and the safety verdicts beside it to
//! the revision it judged. The proto `VerdictData` is the source of its generated schema, and
//! `crates/proto/tests/approval_kinds.rs` keeps the two in agreement.
//!
//! The domain refuses what the schemas cannot: a `complete` reply without an envelope
//! (`read_kind` checks it against the header's status), a band that is none of the five
//! [`Band`] identifiers and a safety verdict's result that is no [`SafetyResult`], which the
//! schema reads as strings, and a safety verdict that [`SafetyVerdict::problem`] refuses. The
//! rules that tie the fields together, such as the confidence lying within its band's range or
//! which subjects need a safe verdict, are the readers' own.

use serde::{Deserialize, Serialize};

use crate::question::null_as_default;
use crate::records::{Band, Doubt};

/// The judgement an assessment, a landing document or a verdict carries under `envelope`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssessmentEnvelope {
    /// The confidence; the readers check that it is at most 100 and within the band's range.
    pub confidence: u32,
    pub band: Band,
    /// The hard trigger identifiers; absent or `null` reads as none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub hard_triggers: Vec<String>,
    /// The decisive reason.
    pub reason: String,
    /// The doubts; absent or `null` reads as none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub doubts: Vec<Doubt>,
}

/// What a safety verdict says of its subjects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyResult {
    /// The change to the subjects is safe.
    Safe,
    /// The change to the subjects is unsafe, or the judge cannot tell.
    Unsafe,
}

/// A judge's verdict on a change to protected paths, on gate changes of a plan, or on a change that
/// fires waived hard triggers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SafetyVerdict {
    /// The exact paths, hard trigger identifiers or own texts of a plan's gate change entries the
    /// verdict is about.
    pub subjects: Vec<String>,
    pub result: SafetyResult,
    /// Why; for an unsafe result, the flaw and its place, or what must be shown.
    pub reason: String,
}

impl SafetyVerdict {
    /// Why the verdict is unusable: no subject, a blank subject or a blank reason.
    pub fn problem(&self) -> Option<&'static str> {
        if self.subjects.is_empty() {
            Some("names no subject")
        } else if self
            .subjects
            .iter()
            .any(|subject| subject.trim().is_empty())
        {
            Some("has a blank subject")
        } else if self.reason.trim().is_empty() {
            Some("has a blank reason")
        } else {
            None
        }
    }
}

/// An assessment's data keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssessmentData {
    /// The envelope; required on a `complete` reply, and may be left out otherwise.
    #[serde(default)]
    pub envelope: Option<AssessmentEnvelope>,
    /// The safety verdicts; absent or `null` reads as none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub safety_verdicts: Vec<SafetyVerdict>,
}

/// A landing document's data keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingData {
    /// The envelope; required on a `complete` reply, and may be left out otherwise.
    #[serde(default)]
    pub envelope: Option<AssessmentEnvelope>,
    /// The safety verdicts; absent or `null` reads as none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub safety_verdicts: Vec<SafetyVerdict>,
}

/// The data of a `verdict`: the one envelope, unchanged, and the safety verdicts beside it, bound
/// to the revision it judged.
///
/// The envelope is required and never `null`, as the rule table refuses; the verdict's reader,
/// `check_verdict`, checks the rules that tie the envelope's fields together, all but those that
/// need the judge's list of triggers, and which subjects need a safe verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictData {
    /// The judgement.
    pub envelope: AssessmentEnvelope,
    /// The digest of the revision judged, on one line and never empty.
    pub revision: String,
    /// The safety verdicts; absent or `null` reads as none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub safety_verdicts: Vec<SafetyVerdict>,
}
