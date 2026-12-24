//! Whether a person's answer ends an interaction by an outcome it offers, with text it takes.
//!
//! [`decide`] takes what the interaction asks for ([`Asked`]), the subject its record shows, and
//! the answer ([`Given`]), and gives the outcome and what becomes of the text ([`Decided`]) or the
//! [`AnswerRefusal`] the answer gets. It checks, in this order:
//!
//! 1. a given subject digest other than [`subject_sha256`] of the subject is
//!    [`AnswerRefusal::StaleSubject`];
//! 2. an outcome the interaction does not [offer](offered) is [`AnswerRefusal::NotOffered`];
//! 3. an escalation's `steer` is [`AnswerRefusal::TextNotTaken`], with or without text, since it
//!    is nothing without a message;
//! 4. a human call answered by a review (the caller gives the review's URL) only records the
//!    review's body, which is never refused, and needs none;
//! 5. other text where the target takes none is [`AnswerRefusal::TextNotTaken`]: only a human
//!    call whose action declares an output named `steer` takes text;
//! 6. an outcome that does not approve, on an action that declares `approves` and takes text,
//!    needs text: [`AnswerRefusal::TextRequired`].
//!
//! Text that is empty or only whitespace counts as none.

use serde_json::Value;

use super::AnswerRefusal;
use crate::digest::{canonical_json, sha256_hex};
use crate::pipeline::Outcome;
use crate::pipeline::action::{Action, ActionImpl};

/// The name of the output that takes a person's text.
pub const STEER_OUTPUT: &str = "steer";

/// The outcomes an escalation offers, those the engine takes.
const ESCALATION: [&str; 3] = ["continue", "steer", "cancel"];

/// The outcomes a `cancelled` interaction offers.
const CANCELLED: [&str; 2] = ["resume", "drop"];

/// What an interaction asks a person for.
#[derive(Clone, Copy, Debug)]
pub enum Asked<'a> {
    /// A human call, of the pinned program's substituted action.
    HumanCall(&'a Action),
    /// An escalation of a run.
    Escalation,
    /// A `cancelled` interaction, which the cancel path leaves for a person.
    Cancelled,
}

/// A person's answer, as the caller gives it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Given<'a> {
    /// The outcome's name.
    pub outcome: &'a str,
    /// The text; a review's body when `review_url` is set.
    pub text: Option<&'a str>,
    /// The URL of the review on the tracker the answer is, if it is one.
    pub review_url: Option<&'a str>,
    /// The subject digest the person was shown, if the caller gives it.
    pub subject_sha256: Option<&'a str>,
}

/// What an answer the interaction takes ends it with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decided {
    /// The outcome.
    pub outcome: Outcome,
    /// The text the outcome row keeps; `None` without text.
    pub text: Option<String>,
    /// Whether the text becomes the action's `steer` output.
    pub steer: bool,
}

/// The outcomes `asked` offers, in its order: a human call's action's, an escalation's
/// `continue`, `steer` and `cancel`, and a `cancelled` interaction's `resume` and `drop`.
pub fn offered(asked: Asked<'_>) -> Vec<Outcome> {
    let named = |names: &[&str]| {
        names
            .iter()
            .filter_map(|name| Outcome::parse(name).ok())
            .collect()
    };
    match asked {
        Asked::HumanCall(action) => action.outcomes.clone(),
        Asked::Escalation => named(&ESCALATION),
        Asked::Cancelled => named(&CANCELLED),
    }
}

/// The subject digest of `subject`: the SHA-256 of its canonical JSON, in lowercase hex.
pub fn subject_sha256(subject: &Value) -> String {
    sha256_hex(&canonical_json(subject))
}

/// Whether an action takes a person's text: whether it declares an output named `steer`.
fn takes_text(action: &Action) -> bool {
    action
        .outputs
        .keys()
        .any(|name| name.as_str() == STEER_OUTPUT)
}

/// Whether `outcome` approves on an action that declares `approves`; `None` on any other.
fn approves(action: &Action, outcome: &Outcome) -> Option<bool> {
    match &action.impl_ {
        ActionImpl::Human { approves, .. } if !approves.is_empty() => {
            Some(approves.contains(outcome))
        }
        _ => None,
    }
}

/// Decides `given` for what `asked` asks, with `subject` the record's subject, as the module
/// documentation says.
pub fn decide(
    asked: Asked<'_>,
    subject: &Value,
    given: Given<'_>,
) -> Result<Decided, AnswerRefusal> {
    if given
        .subject_sha256
        .is_some_and(|digest| digest != subject_sha256(subject))
    {
        return Err(AnswerRefusal::StaleSubject);
    }
    let offered = offered(asked);
    let Some(outcome) = offered
        .iter()
        .find(|outcome| outcome.as_str() == given.outcome)
        .cloned()
    else {
        return Err(AnswerRefusal::NotOffered { offered });
    };
    if matches!(asked, Asked::Escalation) && outcome.as_str() == "steer" {
        return Err(AnswerRefusal::TextNotTaken {
            without_text: false,
        });
    }
    let text = given
        .text
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned);
    let action = match asked {
        Asked::HumanCall(action) => Some(action),
        Asked::Escalation | Asked::Cancelled => None,
    };
    if action.is_some() && given.review_url.is_some() {
        return Ok(Decided {
            outcome,
            text,
            steer: false,
        });
    }
    let takes = action.is_some_and(takes_text);
    if text.is_some() && !takes {
        return Err(AnswerRefusal::TextNotTaken { without_text: true });
    }
    if text.is_none()
        && takes
        && action.and_then(|action| approves(action, &outcome)) == Some(false)
    {
        return Err(AnswerRefusal::TextRequired);
    }
    Ok(Decided {
        steer: text.is_some(),
        outcome,
        text,
    })
}
