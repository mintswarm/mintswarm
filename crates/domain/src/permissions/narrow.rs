//! Narrowing: the prefix a person may allow in place of the harness's suggestion.

use std::fmt;

use super::{AgentPolicy, AllowConflict, ItemRule, ShellCommands, ShellMatcher};

/// Why a narrowed prefix is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NarrowRefusal {
    /// The narrowed matcher is exact, not a prefix.
    Exact,
    /// The suggestion does not cover it.
    NotCovered,
    /// It does not allow the asked command.
    DoesNotCover,
    /// A deny shadows it or overlaps it.
    Conflict(AllowConflict),
}

impl fmt::Display for NarrowRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NarrowRefusal::Exact => "the narrowed matcher is not a prefix",
            NarrowRefusal::NotCovered => "the suggestion does not cover the narrowed prefix",
            NarrowRefusal::DoesNotCover => "the narrowed prefix does not cover the request",
            NarrowRefusal::Conflict(AllowConflict::Shadowed(_)) => {
                "a deny shadows the narrowed prefix"
            }
            NarrowRefusal::Conflict(AllowConflict::Overlaps(_)) => {
                "a deny overlaps the narrowed prefix"
            }
        })
    }
}

impl std::error::Error for NarrowRefusal {}

/// The narrowed prefix, when the suggestion covers it, it allows the asked `commands`, and no
/// deny of the agent's policy or `item_rules` shadows or overlaps it.
///
/// # Errors
///
/// The first of these that fails, in this order: the matcher is a prefix, the suggestion covers
/// it, it covers the request, and no deny gets in its way.
pub fn narrow(
    suggestion: &ShellMatcher,
    narrowed: &ShellMatcher,
    commands: &ShellCommands,
    agent: &AgentPolicy,
    item_rules: &[ItemRule],
) -> Result<ShellMatcher, NarrowRefusal> {
    if narrowed.is_exact() {
        return Err(NarrowRefusal::Exact);
    }
    if !suggestion.covers(narrowed) {
        return Err(NarrowRefusal::NotCovered);
    }
    if !narrowed.allows(commands) {
        return Err(NarrowRefusal::DoesNotCover);
    }
    if let Some(conflict) = agent.allow_conflict(narrowed, item_rules) {
        return Err(NarrowRefusal::Conflict(conflict));
    }
    Ok(narrowed.clone())
}
