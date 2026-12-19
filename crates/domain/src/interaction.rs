//! How an interaction, a job that waits for a person, ends, and what it was asked by.
//!
//! Every interaction but a `capacity` one has a permanent record. It is open while its job is in
//! the queue, and the transaction that deletes the job writes its [`InteractionEnding`].

use crate::engine::DeletionReason;

/// How an interaction ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InteractionEnding {
    /// A person answered it.
    Answered,
    /// A timeout chain ended its wait.
    Deadline,
    /// The plane saw outside mintswarm that a person had already acted.
    Observed,
    /// The work it belongs to finished while it was open.
    Closed,
    /// It went with the work it belonged to, without an answer.
    Withdrawn,
}

impl InteractionEnding {
    /// Every ending.
    pub const ALL: &'static [Self] = &[
        Self::Answered,
        Self::Deadline,
        Self::Observed,
        Self::Closed,
        Self::Withdrawn,
    ];

    /// The ending's stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Deadline => "deadline",
            Self::Observed => "observed",
            Self::Closed => "closed",
            Self::Withdrawn => "withdrawn",
        }
    }

    /// The ending of this stored name, or `None` for any other text.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|ending| ending.as_str() == name)
    }

    /// Whether the ending has to say why: true for the two that end an interaction without
    /// anyone acting on it, [`InteractionEnding::Deadline`] and [`InteractionEnding::Withdrawn`].
    pub const fn needs_reason(self) -> bool {
        matches!(self, Self::Deadline | Self::Withdrawn)
    }
}

impl From<DeletionReason> for InteractionEnding {
    fn from(reason: DeletionReason) -> Self {
        match reason {
            DeletionReason::Deadline => Self::Deadline,
            DeletionReason::Withdrawn => Self::Withdrawn,
        }
    }
}

/// What a running attempt asked a person for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AskKind {
    /// A set of questions, the assumptions it went ahead on among them.
    QuestionSet,
    /// A permission.
    Permission,
}

impl AskKind {
    /// Every kind.
    pub const ALL: &'static [Self] = &[Self::QuestionSet, Self::Permission];

    /// The kind's stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QuestionSet => "question_set",
            Self::Permission => "permission",
        }
    }

    /// The kind of this stored name, or `None` for any other text.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.as_str() == name)
    }
}

/// What a deletion acts on, which decides whether it ends the interactions that outlive a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Extent {
    /// Something inside a run or the run itself: an `escalation` and a `cancelled` interaction
    /// stay for a person.
    Run,
    /// The whole work item, as a close or a drop does: every interaction goes.
    Item,
}

/// How a deletion ends the interactions it deletes. It has no default.
///
/// The interactions its caller names get `ending`. Those that go only because they block a
/// deleted job are [`InteractionEnding::Withdrawn`]. Both get `reason`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndingRule {
    /// The ending of the interactions the caller names.
    pub ending: DeletionReason,
    /// Why; never empty.
    pub reason: String,
    /// What the deletion acts on.
    pub extent: Extent,
}
