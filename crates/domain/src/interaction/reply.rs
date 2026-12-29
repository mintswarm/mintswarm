//! A person's one reply for a work item or a pull request (#339 Decision 8, #926 design §4.3 and
//! §5.6): its entries by short reference, its message and the run the message is for, the faults
//! a reply can have that need no question, and the parts a sent reply removes from a draft.
//!
//! A [`Reply`] holds references, labels as written and text only. Which labels name which options,
//! and the shape rules that need a question, are checked by the plane over the stored questions;
//! [`ReplyFault`] names every fault either check finds, and a reply with any of them is refused
//! whole, as `REPLY_INVALID`.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::question_set::{question_reference, set_reference};
use crate::ids::RunId;

/// The name of the refusal of a reply with any [`ReplyFault`].
pub const REPLY_INVALID: &str = "REPLY_INVALID";

/// A person's reply: answers to some of an item's open question sets, and an optional message,
/// applied together or not at all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// The entries, in the order they were written.
    #[serde(default)]
    pub entries: Vec<ReplyEntry>,
    /// The message, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The live run the message is for, when the person names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunId>,
}

impl Reply {
    /// The message, when there is one that is not empty or only white space: a blank message
    /// counts as none, as blank answer text does.
    pub fn message_text(&self) -> Option<&str> {
        self.message
            .as_deref()
            .filter(|message| !message.trim().is_empty())
    }
}

/// One entry of a reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplyEntry {
    /// The answer to one question: the options named by label, and free text. With no option
    /// the text is the answer; with options it is the notes.
    Answer {
        /// The set's rank among the item's question sets, from 1.
        set: u64,
        /// The question's id within the set.
        question: String,
        /// The options' labels, as written.
        #[serde(default)]
        labels: Vec<String>,
        /// The text, when there is any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// `investigate`: the set's other outcome, with optional text.
    Investigate {
        /// The set's rank among the item's question sets, from 1.
        set: u64,
        /// The text, when there is any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

impl ReplyEntry {
    /// The rank of the set the entry is for.
    pub fn set(&self) -> u64 {
        match self {
            Self::Answer { set, .. } | Self::Investigate { set, .. } => *set,
        }
    }

    /// The entry's reference: `s<n>/<id>` for an answer, `s<n>` for `investigate`.
    pub fn reference(&self) -> Reference {
        match self {
            Self::Answer { set, question, .. } => Reference::Question(*set, question.clone()),
            Self::Investigate { set, .. } => Reference::Set(*set),
        }
    }
}

/// A short reference: `s3` for a work item's third question set, `s3/q1` for its question `q1`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reference {
    /// A set, by its rank from 1.
    Set(u64),
    /// A question, by its set's rank and its id.
    Question(u64, String),
}

/// Why a text is no short reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadReference(pub String);

impl fmt::Display for BadReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is no short reference such as `s3` or `s3/q1`",
            self.0
        )
    }
}

impl std::error::Error for BadReference {}

impl Reference {
    /// Reads `s<n>` or `s<n>/<id>`: `n` a decimal from 1 without leading zeros, and `id` a
    /// non-empty run of letters, digits, `_` and `-`.
    pub fn parse(text: &str) -> Result<Self, BadReference> {
        let bad = || BadReference(text.to_owned());
        let rest = text.strip_prefix('s').ok_or_else(bad)?;
        let (rank, question) = match rest.split_once('/') {
            Some((rank, question)) => (rank, Some(question)),
            None => (rest, None),
        };
        if rank.is_empty() || rank.starts_with('0') || !rank.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let rank: u64 = rank.parse().map_err(|_| bad())?;
        match question {
            None => Ok(Self::Set(rank)),
            Some(id)
                if !id.is_empty()
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') =>
            {
                Ok(Self::Question(rank, id.to_owned()))
            }
            Some(_) => Err(bad()),
        }
    }

    /// The rank of the set it names.
    pub fn set(&self) -> u64 {
        match self {
            Self::Set(set) | Self::Question(set, _) => *set,
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Set(set) => f.write_str(&set_reference(*set)),
            Self::Question(set, id) => f.write_str(&question_reference(&set_reference(*set), id)),
        }
    }
}

/// What is wrong with a reply, by its stable name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FaultKind {
    /// The reference names no question set of the item, or no question of its set.
    UnknownReference,
    /// The reply holds the reference twice.
    RepeatedEntry,
    /// No option of the question has the label.
    UnknownLabel,
    /// Two labels name one option.
    RepeatedLabel,
    /// The question's shape takes fewer options than the answer names.
    TooManyOptions,
    /// An `open` question takes no option: its answer is the text below its head line.
    OptionsOnOpen,
    /// The answer names no option and gives no text.
    EmptyAnswer,
    /// The reply settles the set of a `must_decide` question it leaves out.
    MustDecideLeftOut,
    /// A `recommended` question left out has no recommendation to take.
    NoRecommendation,
    /// The reference names an assumption, whose responses are not taken yet.
    AssumptionNotTaken,
    /// `investigate` beside answers of the same set.
    InvestigateWithAnswers,
    /// `investigate` of a set without blocking questions.
    NothingToInvestigate,
    /// A reply on a pull request names a question set, which only a work item has.
    NoSetsOnPull,
    /// The reply holds neither an entry nor a message.
    EmptyReply,
}

impl FaultKind {
    /// Every kind, in the order of their names in the docs.
    pub const ALL: &'static [Self] = &[
        Self::UnknownReference,
        Self::RepeatedEntry,
        Self::UnknownLabel,
        Self::RepeatedLabel,
        Self::TooManyOptions,
        Self::OptionsOnOpen,
        Self::EmptyAnswer,
        Self::MustDecideLeftOut,
        Self::NoRecommendation,
        Self::AssumptionNotTaken,
        Self::InvestigateWithAnswers,
        Self::NothingToInvestigate,
        Self::NoSetsOnPull,
        Self::EmptyReply,
    ];

    /// The fault's stable name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnknownReference => "UNKNOWN_REFERENCE",
            Self::RepeatedEntry => "REPEATED_ENTRY",
            Self::UnknownLabel => "UNKNOWN_LABEL",
            Self::RepeatedLabel => "REPEATED_LABEL",
            Self::TooManyOptions => "TOO_MANY_OPTIONS",
            Self::OptionsOnOpen => "OPTIONS_ON_OPEN",
            Self::EmptyAnswer => "EMPTY_ANSWER",
            Self::MustDecideLeftOut => "MUST_DECIDE_LEFT_OUT",
            Self::NoRecommendation => "NO_RECOMMENDATION",
            Self::AssumptionNotTaken => "ASSUMPTION_NOT_TAKEN",
            Self::InvestigateWithAnswers => "INVESTIGATE_WITH_ANSWERS",
            Self::NothingToInvestigate => "NOTHING_TO_INVESTIGATE",
            Self::NoSetsOnPull => "NO_SETS_ON_PULL",
            Self::EmptyReply => "EMPTY_REPLY",
        }
    }
}

/// One fault of a reply: the entry's reference, `None` for a fault of the whole reply, and its
/// kind.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReplyFault {
    /// The reference of the entry, set or question at fault; `None` for the whole reply.
    pub reference: Option<Reference>,
    /// What is wrong.
    pub kind: FaultKind,
}

impl ReplyFault {
    /// A fault of `kind` at `reference`.
    pub fn at(reference: Reference, kind: FaultKind) -> Self {
        Self {
            reference: Some(reference),
            kind,
        }
    }

    /// The fault's stable name.
    pub fn name(&self) -> &'static str {
        self.kind.name()
    }
}

/// Where an answer to a question came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// The person chose it.
    Person,
    /// The person left the question out, and it takes the stage's recommendation.
    Recommendation,
}

impl Source {
    /// The source's stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Recommendation => "recommendation",
        }
    }
}

/// The faults of `reply` that need no question: a repeated reference, `investigate` beside
/// answers of its set, and a reply with neither an entry nor a message, a blank message counting as none. Each fault is given once,
/// in the order of the entries.
pub fn structure_faults(reply: &Reply) -> Vec<ReplyFault> {
    let mut faults = Vec::new();
    if reply.entries.is_empty() && reply.message_text().is_none() {
        faults.push(ReplyFault {
            reference: None,
            kind: FaultKind::EmptyReply,
        });
    }
    let mut seen = BTreeSet::new();
    for entry in &reply.entries {
        let reference = entry.reference();
        if !seen.insert(reference.clone()) {
            push_once(
                &mut faults,
                ReplyFault::at(reference, FaultKind::RepeatedEntry),
            );
        }
    }
    let investigated: BTreeSet<u64> = reply
        .entries
        .iter()
        .filter(|entry| matches!(entry, ReplyEntry::Investigate { .. }))
        .map(ReplyEntry::set)
        .collect();
    for set in investigated {
        let answered = reply
            .entries
            .iter()
            .any(|entry| matches!(entry, ReplyEntry::Answer { set: s, .. } if *s == set));
        if answered {
            push_once(
                &mut faults,
                ReplyFault::at(Reference::Set(set), FaultKind::InvestigateWithAnswers),
            );
        }
    }
    faults
}

fn push_once(faults: &mut Vec<ReplyFault>, fault: ReplyFault) {
    if !faults.contains(&fault) {
        faults.push(fault);
    }
}

/// Why a message is for no run: it names one that is no live run of the item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunEnded<R> {
    /// The item's live runs, first admitted first.
    pub live: Vec<R>,
}

/// The run a message is for (#926 design §7.1):
///
/// 1. the run it names, `named`, when that is one of the `live` runs, which are given first
///    admitted first; [`RunEnded`] with them when it is not;
/// 2. else the one live run that every entry it came with shares, `entry_runs` giving each
///    entry's run;
/// 3. else the item's [`default_run`], its first-admitted live run;
/// 4. else none.
pub fn message_run<R: Clone + PartialEq>(
    named: Option<&R>,
    live: &[R],
    entry_runs: &[Option<R>],
) -> Result<Option<R>, RunEnded<R>> {
    if let Some(named) = named {
        return if live.contains(named) {
            Ok(Some(named.clone()))
        } else {
            Err(RunEnded {
                live: live.to_vec(),
            })
        };
    }
    if let Some((Some(first), rest)) = entry_runs.split_first()
        && rest.iter().all(|run| run.as_ref() == Some(first))
        && live.contains(first)
    {
        return Ok(Some(first.clone()));
    }
    Ok(default_run(live).cloned())
}

/// The default run of an item whose `live` runs are given first admitted first: the first of
/// them, the item's first-admitted live run; `None` when it has no live run. A message that names
/// no run and whose sets share no live run goes to it, and the Control API marks it.
pub fn default_run<R>(live: &[R]) -> Option<&R> {
    live.first()
}

/// `draft` without what `sent` sent: the entries with a reference `sent` holds, and the message
/// with its run when `sent` has a message. `None` when nothing is left.
pub fn trim(draft: &Reply, sent: &Reply) -> Option<Reply> {
    let gone: BTreeSet<Reference> = sent.entries.iter().map(ReplyEntry::reference).collect();
    let entries: Vec<ReplyEntry> = draft
        .entries
        .iter()
        .filter(|entry| !gone.contains(&entry.reference()))
        .cloned()
        .collect();
    let (message, run) = match (sent.message_text(), draft.message_text()) {
        (None, Some(message)) => (Some(message.to_owned()), draft.run.clone()),
        _ => (None, None),
    };
    (!entries.is_empty() || message.is_some()).then_some(Reply {
        entries,
        message,
        run,
    })
}
