//! The data keys of an assessment's and a landing document's frontmatter: the envelope, which
//! carries the judgement's confidence, band, hard triggers, decisive reason and doubts. The proto
//! `AssessmentData` and `LandingData` are the source of the generated schemas; these types read
//! the same keys, and `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! The envelope has a third holder: [`VerdictData`], the data of a `verdict`, the data-only kind
//! an assessing action outputs, which binds the same envelope to the revision it judged. The proto
//! `VerdictData` is the source of its generated schema, and `crates/proto/tests/approval_kinds.rs`
//! keeps the two in agreement.
//!
//! The domain refuses two things the schemas cannot: a `complete` reply without an envelope
//! (`read_kind` checks it against the header's status), and a band that is none of the five
//! [`Band`] identifiers, which the schema reads as a string. The rules that tie the fields
//! together, such as the confidence lying within its band's range, are the readers' own.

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

/// An assessment's data keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssessmentData {
    /// The envelope; required on a `complete` reply, and may be left out otherwise.
    #[serde(default)]
    pub envelope: Option<AssessmentEnvelope>,
}

/// A landing document's data keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingData {
    /// The envelope; required on a `complete` reply, and may be left out otherwise.
    #[serde(default)]
    pub envelope: Option<AssessmentEnvelope>,
}

/// The data of a `verdict`: the one envelope, unchanged, bound to the revision it judged.
///
/// The envelope is required and never `null`, as the rule table refuses; the verdict's reader,
/// `check_verdict`, checks the rules that tie the envelope's fields together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictData {
    /// The judgement.
    pub envelope: AssessmentEnvelope,
    /// The digest of the revision judged, on one line and never empty.
    pub revision: String,
}
