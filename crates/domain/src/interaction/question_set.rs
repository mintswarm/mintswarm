//! What becomes of a question set a running attempt puts to a person (#926 design §6.2): the
//! decision of its opening transaction, and the short references by which people and stages
//! name the set and its questions.
//!
//! The opening transaction reads what it needs, whether the asking job already holds a set for
//! the request id and whether the questions break the question rules, and [`decide`] says what
//! it does. Its questions are domain values: the caller maps each question's kind to its
//! [`Role`].

/// What a question does to the asking job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// A `must_decide` or `recommended` question: a person answers it before the job goes on.
    Blocking,
    /// An `assumption`: the stage went ahead on it, and a person reviews it later.
    Assumption,
}

/// One question of a set, as the decision reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetQuestion {
    /// The question's id within the set, for example `q1`.
    pub id: String,
    /// What it does to the asking job.
    pub role: Role,
}

/// What the opening transaction does with a question set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The asking job already holds a set for the request id: the first acknowledgement is read
    /// again and nothing is written.
    Replay,
    /// The questions break the question rules: the set is refused with every violation, and
    /// nothing is written.
    Violations,
    /// The set opens.
    Open {
        /// The ids of the blocking questions, in the set's order, which one interaction holds;
        /// empty when no question blocks.
        blocking: Vec<String>,
        /// The ids of the assumptions, in the set's order, each its own interaction.
        assumptions: Vec<String>,
    },
}

impl Decision {
    /// Whether the opened set blocks the asking job: true exactly when it holds a blocking
    /// question. False for a replay or a refusal, which open nothing.
    pub fn blocks(&self) -> bool {
        matches!(self, Self::Open { blocking, .. } if !blocking.is_empty())
    }
}

/// The decision for a set of `questions`: [`Decision::Replay`] when `replayed`, else
/// [`Decision::Violations`] when the questions `has_violations`, else [`Decision::Open`] with
/// the blocking questions and the assumptions apart.
pub fn decide(replayed: bool, has_violations: bool, questions: &[SetQuestion]) -> Decision {
    if replayed {
        return Decision::Replay;
    }
    if has_violations {
        return Decision::Violations;
    }
    let of = |role: Role| -> Vec<String> {
        questions
            .iter()
            .filter(|question| question.role == role)
            .map(|question| question.id.clone())
            .collect()
    };
    Decision::Open {
        blocking: of(Role::Blocking),
        assumptions: of(Role::Assumption),
    }
}

/// The short reference of a work item's question set of `rank`, its place by id among the
/// item's question sets from 1: `s3` for the third.
pub fn set_reference(rank: u64) -> String {
    format!("s{rank}")
}

/// The short reference of question `id` of the set referenced `set`: `s3/q1`.
pub fn question_reference(set: &str, id: &str) -> String {
    format!("{set}/{id}")
}
