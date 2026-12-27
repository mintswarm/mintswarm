//! Agent capabilities, and the matchers that say which of their uses a permission rule covers,
//! described in `docs/architecture/permissions.md`.
//!
//! A shell command is first read by [`lex`] into simple commands or [`Unclassified`], and a
//! [`ShellMatcher`] takes only what was read. A [`PathGlob`] matches a [`WorktreePath`].
//!
//! [`build_policy`] builds the [`Policy`] of a project's agents from their capabilities, the
//! [`Ceiling`] and the grant files, and [`Policy::decide`] judges one tool call against it.
//!
//! A permission request's command is an [`AskedCommand`]. [`offers`] and [`answer_rule`] are the
//! answer table: what a person is offered and the item rule each answer becomes. [`narrow`]
//! checks an allow similar's narrowed prefix, and [`raw_allow_refusal`] is the raw-allow test,
//! which reads an unclassified command with the shell [`parse`]r.
//! Nothing here does I/O: the caller reads the documents and resolves the paths.

/// Implements serde for a document type that derives it with `#[serde(remote = "Self")]`, so that
/// the type is read from a mapping only. A derived reader also takes a list of the fields in
/// order, which the generated schemas refuse and which would read an empty list as a document
/// with every default.
macro_rules! read_from_mapping {
    ($ty:ident) => {
        impl<'de> ::serde::Deserialize<'de> for $ty {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                struct Mapping;

                impl<'de> ::serde::de::Visitor<'de> for Mapping {
                    type Value = $ty;

                    fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.write_str("a mapping")
                    }

                    fn visit_map<A: ::serde::de::MapAccess<'de>>(
                        self,
                        map: A,
                    ) -> Result<$ty, A::Error> {
                        // The derived function, not this trait's.
                        $ty::deserialize(::serde::de::value::MapAccessDeserializer::new(map))
                    }
                }

                deserializer.deserialize_map(Mapping)
            }
        }

        impl ::serde::Serialize for $ty {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                // The derived function, not this trait's.
                $ty::serialize(self, serializer)
            }
        }
    };
}

mod answer;
mod build;
mod call;
mod ceiling;
mod decide;
mod glob;
mod lexer;
mod matcher;
mod narrow;
pub mod parse;
mod policy;
mod raw_allow;
mod rule;
mod shell;

pub use answer::{
    AllowOffer, AnswerRefusal, AskedCommand, AskedText, Offers, PersonAnswer, answer_rule, offers,
};
pub use build::{BuildError, BuildProblem, DeclaredCapabilities, PolicyBuild, build_policy};
pub use call::{
    CommandDigest, CommandReading, Harness, ItemRule, ItemRuleTarget, ResolvedPath, SearchUse,
    ShellUse, ToolCall, ToolInput, received_command,
};
pub(crate) use ceiling::distinct_capabilities;
pub use ceiling::{Ceiling, Network};
pub use decide::{AskReason, Decision, Step, Trace};
pub use glob::{PathGlob, WorktreePath};
pub use lexer::{
    Redirection, RedirectionOperator, ShellCommands, SimpleCommand, Unclassified, Word, lex,
};
pub use matcher::{BadMatcher, Matcher};
pub use narrow::{NarrowRefusal, narrow};
pub use parse::{ParseRefusal, Script, parse};
pub use policy::{AgentPolicy, AllowConflict, DenyRule, Policy, PolicyRule};
pub use raw_allow::{RAW_ALLOW_COMMANDS, raw_allow_refusal};
pub use rule::{CeilingFile, Effect, GrantFile, Rule, RuleSource, UnreadableFile};
pub use shell::ShellMatcher;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::named_enum;

named_enum! {
    /// A kind of action a pipeline agent may take. The runner maps each one to the harness's
    /// tools.
    #[derive(Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    pub enum Capability {
        /// Read files in the worktree.
        Read => "read",
        /// Search file names and contents.
        Search => "search",
        /// Run shell commands.
        Shell => "shell",
        /// Edit and create files in the repository.
        Edit => "edit",
    }
}

impl Capability {
    /// The capability a definition names `name`.
    pub fn from_name(name: &str) -> Option<Capability> {
        Capability::ALL
            .iter()
            .copied()
            .find(|capability| capability.as_str() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::Capability;

    #[test]
    fn the_four_capabilities_read_back_from_their_names() {
        let names: Vec<&str> = Capability::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(names, ["read", "search", "shell", "edit"]);
        for &capability in Capability::ALL {
            assert_eq!(Capability::from_name(capability.as_str()), Some(capability));
        }
    }

    #[test]
    fn an_unknown_name_is_no_capability() {
        for name in ["", "Read", "write", "shell "] {
            assert_eq!(Capability::from_name(name), None, "{name:?}");
        }
    }
}
