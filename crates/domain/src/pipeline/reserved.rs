//! The reserved words of the pipeline language: the one list of the names no entry and no `as:`
//! name may take.
//!
//! A reserved word is a control or state word, or the name of a built-in action, a built-in kind,
//! a provider or a provided kind. The loader refuses each one at phase 2 as an agent, kind, action or pipeline
//! name and as an `as:` name.

use std::collections::BTreeSet;

use super::builtins;
use crate::artefact::ArtefactKind;

/// The control and state words. `default` is a routing key.
pub const CONTROL_WORDS: [&str; 9] = [
    "do_step", "skip", "skip_to", "restart", "exit", "stop", "rematch", "reset", "default",
];

/// The built-in actions: the closed catalogue in code, which documents call and never define.
pub const BUILTIN_ACTIONS: [&str; 31] = [
    "add_label",
    "assign",
    "await_children",
    "await_event",
    "build_package",
    "check_external_steps",
    "check_review",
    "check_verdict",
    "close_issue",
    "commit",
    "decomposition_floor",
    "escalate",
    "file_tickets",
    "index_corpus",
    "land_glossary",
    "landing_floor",
    "mark_pr_ready",
    "merge",
    "merge_work_branch",
    "open_draft_pr",
    "plan_floor",
    "post_comment",
    "post_review",
    "propose_glossary",
    "publish",
    "push",
    "record_decisions",
    "release_assignments",
    "request_review",
    "resolve_threads",
    "set_issue_type",
];

/// The providers: the closed list of named inputs a call site binds with `{ provided: <name> }`.
pub const PROVIDERS: [&str; 14] = [
    "issue",
    "glossary",
    "ancestor_decisions",
    "tenets",
    "memories",
    "corpus_seed",
    "memory_index",
    "pr_diff",
    "pr_delta",
    "kept_rounds",
    "comment",
    "refusal",
    "previous_run",
    "origin_run",
];

/// The built-in kinds: the data-only [`ArtefactKind`] values.
pub fn builtin_kinds() -> impl Iterator<Item = ArtefactKind> {
    ArtefactKind::ALL
        .iter()
        .copied()
        .filter(|kind| kind.is_data_only())
}

/// Which list holds a reserved word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reserved {
    /// A control or state word.
    Control,
    /// A built-in action's name.
    BuiltinAction,
    /// A built-in kind's name.
    BuiltinKind,
    /// A provider's name.
    Provider,
    /// The name of a kind a provider supplies and no artefact kind registers, such as `decisions`.
    ProvidedKind,
}

/// The first list that holds `name`, checked in the order control words, built-in actions,
/// built-in kinds, providers and provided kinds; `None` when no list holds it.
pub fn reserved(name: &str) -> Option<Reserved> {
    if CONTROL_WORDS.contains(&name) {
        Some(Reserved::Control)
    } else if BUILTIN_ACTIONS.contains(&name) {
        Some(Reserved::BuiltinAction)
    } else if builtin_kinds().any(|kind| kind.as_str() == name) {
        Some(Reserved::BuiltinKind)
    } else if PROVIDERS.contains(&name) {
        Some(Reserved::Provider)
    } else if builtins::provided_kinds().any(|kind| kind == name) {
        Some(Reserved::ProvidedKind)
    } else {
        None
    }
}

/// Whether `name` is a reserved word.
pub fn is_reserved(name: &str) -> bool {
    reserved(name).is_some()
}

/// Every reserved word once, sorted.
pub fn reserved_words() -> impl Iterator<Item = &'static str> {
    let words: BTreeSet<&'static str> = CONTROL_WORDS
        .iter()
        .chain(BUILTIN_ACTIONS.iter())
        .chain(PROVIDERS.iter())
        .copied()
        .chain(builtin_kinds().map(|kind| kind.as_str()))
        .chain(builtins::provided_kinds())
        .collect();
    words.into_iter()
}
