//! How an interaction, a job that waits for a person, ends, and what it was asked by.
//!
//! Every interaction but a `capacity` one has a permanent record. It is open while its job is in
//! the queue, and the transaction that deletes the job writes its [`InteractionEnding`].
//! [`answerable`] decides whether a person's answer may end it, and [`outcome::decide`] whether
//! the answer's outcome and text fit what it asks. [`reply`] is a person's one reply for an item,
//! which answers its question sets by short reference, with the faults that need no question.
//! [`attention`] holds what the Control API's attention reads serve: the served subject and its
//! digest, the groups and order of the rows and the default view.

pub mod attention;
pub mod notice;
pub mod outcome;
pub mod question_set;
pub mod reply;

use std::time::SystemTime;

use crate::engine::DeletionReason;
use crate::ids::IdentityId;
use crate::ownership::Client;
use crate::pipeline::Outcome;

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

/// The person who answers an interaction and the client they use. It names them by their
/// identity, their tracker login, or both, so an answer by nobody cannot be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answerer {
    /// A person without a linked tracker login.
    Identity {
        /// Who answers.
        identity: IdentityId,
        /// Where.
        client: Client,
    },
    /// A person known only by their tracker login.
    Login {
        /// Who answers.
        login: String,
        /// Where.
        client: Client,
    },
    /// A person whose identity has a linked tracker login.
    Linked {
        /// Who answers.
        identity: IdentityId,
        /// Their tracker login.
        login: String,
        /// Where.
        client: Client,
    },
}

impl Answerer {
    /// The identity, the tracker login and the client, as an outcome records them.
    pub fn into_parts(self) -> (Option<IdentityId>, Option<String>, Client) {
        match self {
            Self::Identity { identity, client } => (Some(identity), None, client),
            Self::Login { login, client } => (None, Some(login), client),
            Self::Linked {
                identity,
                login,
                client,
            } => (Some(identity), Some(login), client),
        }
    }
}

/// How an interaction ended, as its outcome records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedEnding {
    /// The ending.
    pub ending: InteractionEnding,
    /// When it ended.
    pub at: SystemTime,
    /// Why, when the ending says so.
    pub reason: Option<String>,
    /// Who ended it, if a person with an identity did.
    pub identity: Option<IdentityId>,
    /// Their tracker login, if known.
    pub login: Option<String>,
    /// Where they did it.
    pub client: Option<Client>,
}

/// What an answer finds under an interaction's id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FoundInteraction {
    /// The interaction is open: its job is in the queue.
    Open {
        /// Whether it is held: its job is cancelled while its work item waits for a person to
        /// resume or drop it.
        held: bool,
        /// Whether a job still blocks its job.
        blocked: bool,
    },
    /// The interaction has ended.
    Ended(RecordedEnding),
}

/// Why an answer is refused. A refused answer changes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerRefusal {
    /// No interaction has the id.
    NotFound,
    /// The interaction is held.
    Held,
    /// A job still blocks the interaction, so it is not answerable yet.
    Blocked,
    /// An earlier answer won. What its outcome does not record is `None`.
    AlreadyAnswered {
        /// When it was answered.
        at: SystemTime,
        /// Who answered, if they have an identity.
        identity: Option<IdentityId>,
        /// Their tracker login, if known.
        login: Option<String>,
        /// Where they answered.
        client: Option<Client>,
    },
    /// The interaction ended without an answer.
    Ended {
        /// How.
        ending: InteractionEnding,
        /// Why; always set for `deadline` and `withdrawn`.
        reason: Option<String>,
        /// When.
        at: SystemTime,
    },
    /// The answer gives a subject digest other than the one of what the person was shown.
    StaleSubject,
    /// The person may not end the interaction, such as a notice that does not name them, given by
    /// someone without write access.
    NotPermitted,
    /// The interaction does not offer the outcome.
    NotOffered {
        /// The outcomes it offers, in its order.
        offered: Vec<Outcome>,
    },
    /// The answer gives text that would reach no stage.
    TextNotTaken {
        /// Whether the outcome can be given without the text; false for an escalation's
        /// `steer`, which is nothing without it.
        without_text: bool,
    },
    /// The outcome needs text, and the answer gives none.
    TextRequired,
}

impl AnswerRefusal {
    /// The refusal's stable name, or `None` for a refusal that has none. An interaction that
    /// ended at its deadline or was observed is as resolved as an answered one.
    pub const fn name(&self) -> Option<&'static str> {
        match self {
            Self::NotFound => None,
            Self::Held => Some("INTERACTION_HELD"),
            Self::Blocked => Some("NOT_ANSWERABLE"),
            Self::AlreadyAnswered { .. }
            | Self::Ended {
                ending:
                    InteractionEnding::Answered
                    | InteractionEnding::Deadline
                    | InteractionEnding::Observed,
                ..
            } => Some("ALREADY_RESOLVED"),
            Self::Ended {
                ending: InteractionEnding::Withdrawn | InteractionEnding::Closed,
                ..
            } => Some("INTERACTION_WITHDRAWN"),
            Self::StaleSubject => Some("STALE_SUBJECT"),
            Self::NotPermitted => Some("NOT_PERMITTED"),
            Self::NotOffered { .. } => Some("OUTCOME_NOT_OFFERED"),
            Self::TextNotTaken { .. } => Some("TEXT_NOT_TAKEN"),
            Self::TextRequired => Some("TEXT_REQUIRED"),
        }
    }

    /// What the refusal tells the person beyond its name, or `None` when its name says it all.
    pub const fn explanation(&self) -> Option<&'static str> {
        match self {
            Self::TextNotTaken { without_text: true } => {
                Some("The text would reach no stage. The outcome can be given without it.")
            }
            Self::TextNotTaken {
                without_text: false,
            } => Some(
                "The text would reach no stage, and the outcome is nothing without it, so it \
                 cannot be given until messages are delivered.",
            ),
            _ => None,
        }
    }
}

/// Whether a person's answer may end the interaction `found` under its id, `None` when no
/// interaction has it. The first answer wins, and an interaction that is both held and blocked is
/// refused as held.
pub fn answerable(found: Option<FoundInteraction>) -> Result<(), AnswerRefusal> {
    match found {
        None => Err(AnswerRefusal::NotFound),
        Some(FoundInteraction::Ended(ended)) => Err(match ended.ending {
            InteractionEnding::Answered => AnswerRefusal::AlreadyAnswered {
                at: ended.at,
                identity: ended.identity,
                login: ended.login,
                client: ended.client,
            },
            ending => AnswerRefusal::Ended {
                ending,
                reason: ended.reason,
                at: ended.at,
            },
        }),
        Some(FoundInteraction::Open { held: true, .. }) => Err(AnswerRefusal::Held),
        Some(FoundInteraction::Open { blocked: true, .. }) => Err(AnswerRefusal::Blocked),
        Some(FoundInteraction::Open { .. }) => Ok(()),
    }
}
