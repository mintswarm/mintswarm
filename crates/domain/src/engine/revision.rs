//! Revisions: the key that names one, what the state holds of one, and the planned revision a
//! plan carries to record, with what the review log reads of it.

use serde::{Deserialize, Serialize};

use crate::ids::{FrameId, RunId};
use crate::pipeline::load::{CallPlace, Sha256};
use crate::pipeline::{CallPath, Name};

/// What names a revision within its run: its frame, the place of the call that produced it,
/// its call path and its output. Its pass is that of the place ([`RevisionKey::pass`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionKey {
    /// The frame.
    pub frame: FrameId,
    /// The place of the call in the frame.
    pub place: CallPlace,
    /// The call path of its call site.
    pub path: CallPath,
    /// The output.
    pub output: Name,
}

impl RevisionKey {
    /// The pass it was produced in: its place's.
    pub fn pass(&self) -> u32 {
        self.place.pass
    }
}

/// A revision of any run, by its run and key, never by an id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionRef {
    /// The run.
    pub run: RunId,
    /// The key within the run.
    pub key: RevisionKey,
}

/// A revision: its key, its kind and content, and its validity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    /// Its key.
    pub key: RevisionKey,
    /// Its artefact kind.
    pub kind: Name,
    /// The sha256 of its content.
    pub sha256: Sha256,
    /// Its validity.
    pub validity: Validity,
}

/// A revision's stored validity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Validity {
    /// It is valid.
    Valid,
    /// A newer revision of its call path and output in its frame replaced it.
    Superseded,
    /// It counts as absent, for one of three reasons: its frame was abandoned with no successor,
    /// its job came late, or an ordinary `skip` or a status ended its call site after the call had
    /// finished. The accepting `skip` of an `exceeded` chain invalidates nothing. Only a `rewind`
    /// chain and, but for a late one, `previous_run` still read it.
    Invalidated,
}

/// A revision a plan records, with where it comes from.
///
/// A plan lists its revisions in the order they are inserted, an original before its copies,
/// since the store refuses a reference to a revision it does not have yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedRevision {
    /// The revision.
    pub revision: Revision,
    /// Where it comes from.
    pub source: RevisionSource,
}

/// Where a planned revision comes from: a job produced it, or a sequence's declared output
/// repeats another revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevisionSource {
    /// The finished job produced it.
    Produced {
        /// Whether the call was made because a review's loop ran out.
        at_review_cap: bool,
        /// What it judged.
        judged: Judged,
        /// The review it responds to; `None` when it responds to none.
        responds_to: Option<RevisionRef>,
    },
    /// It is a copy, which no job produced: a sequence's declared output that repeats a revision
    /// of its frame.
    Copy {
        /// The revision it repeats.
        of: RevisionRef,
    },
}

/// What a produced revision judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judged {
    /// Nothing.
    Nothing,
    /// An artefact, by its kind and sha256.
    Artefact {
        /// Its artefact kind.
        kind: Name,
        /// The sha256 of its content.
        sha256: Sha256,
    },
    /// The pull request's diff; the writer adds its head commit.
    PrDiff,
    /// The pull request's own changes since the last merge; the writer adds its head commit.
    PrDelta,
    /// What the review it responds to judged.
    AsReferred,
}
