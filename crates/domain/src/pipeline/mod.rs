//! The pipeline definition language's types: checked scalar forms, agents, custom kinds,
//! actions, call sites, chains, `rounds` entries, timeouts and check keys, and at the document level the root
//! document, pipelines, triggers, import entries and a pipeline pack's `pack.yaml`.
//!
//! `docs/architecture/pipelines.md` fixes the spelling these types parse. Every scalar form is a
//! checked newtype that refuses a malformed string, every structural type refuses unknown keys,
//! and every position that takes more than one form reads its discriminant itself, with no
//! untagged choice and no flattening. Kind, action and call names stay strings ([`Name`]): which
//! kinds and actions exist is the loader's question, not the parser's, and so is the refusal of a
//! reserved word ([`reserved`]) as an entry name or an `as:` name. [`builtins`] keys the
//! built-in actions' signatures and the provider table by those reserved names. [`events`] holds
//! the closed catalogue of the external events an `await_event` call waits for, with the `github`
//! source's predicates.
//!
//! [`load`] is the pipeline loader: it checks a project's documents and their imported pipeline
//! packs in numbered phases over one intermediate representation. [`schema`] compiles a custom
//! kind's JSON Schema 2020-12 frontmatter schema, never retrieving a reference, and validates
//! frontmatter values against it. [`ahead`] walks a compiled program from a run's active frames
//! for an agent call still ahead ([`agent_call_ahead`]). [`testing`], behind the
//! `test-fixtures` feature, simulates a call list's loop counters for tests.

use std::fmt;

/// A string a scalar form refused, or a mapping a discriminated position refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormError {
    /// The form, such as `artefact reference`.
    pub form: &'static str,
    /// The refused value as written.
    pub value: String,
    /// Why it was refused.
    pub reason: String,
}

impl FormError {
    /// A refusal of `value` as a `form`, for `reason`.
    pub fn new(form: &'static str, value: impl Into<String>, reason: impl Into<String>) -> Self {
        FormError {
            form,
            value: value.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for FormError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a {}: {}",
            self.value, self.form, self.reason
        )
    }
}

impl std::error::Error for FormError {}

/// Implements the string conversions of a scalar form that has `parse` and `Display`, and, unless
/// `custom_schema` is given, its schema: a string matching the type's `pattern()`. The type
/// itself derives serde with `try_from = "String"` and `into = "String"`.
macro_rules! string_form {
    ($ty:ident, $description:literal) => {
        string_form!($ty, custom_schema);

        impl ::schemars::JsonSchema for $ty {
            fn schema_name() -> ::std::borrow::Cow<'static, str> {
                stringify!($ty).into()
            }

            fn json_schema(_: &mut ::schemars::SchemaGenerator) -> ::schemars::Schema {
                ::schemars::json_schema!({
                    "type": "string",
                    "pattern": $ty::pattern(),
                    "description": $description,
                })
            }
        }
    };
    ($ty:ident, custom_schema) => {
        impl TryFrom<String> for $ty {
            type Error = $crate::pipeline::FormError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                $ty::parse(&value)
            }
        }

        impl TryFrom<&str> for $ty {
            type Error = $crate::pipeline::FormError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                $ty::parse(value)
            }
        }

        impl ::std::str::FromStr for $ty {
            type Err = $crate::pipeline::FormError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                $ty::parse(value)
            }
        }

        impl From<$ty> for String {
            fn from(value: $ty) -> String {
                value.to_string()
            }
        }
    };
}

pub mod action;
pub mod agent;
pub mod ahead;
pub mod builtins;
pub mod call;
pub mod check;
pub mod document;
pub mod events;
pub mod interpolation;
pub mod load;
pub mod refs;
pub mod reserved;
pub mod scalar;
pub mod schema;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod testing;
pub mod trigger;

pub use action::{
    Action, ActionImpl, EvidenceDecl, EvidenceSubject, InputDecl, Kinds, OutcomeMap, OutputDecl,
    ParamDecl, StatusKey, StatusMap, Who, WorkState,
};
pub use agent::{Agent, CustomKind, FrontmatterDecl, KindFormat};
pub use ahead::{ActiveFrame, agent_call_ahead};
pub use call::{CallSite, Chain, ChainEntry, Reset, RoundsEntry, TimeoutStep};
pub use check::{CheckConclusion, CheckName, CheckSpec};
pub use document::{
    Actions, Document, Import, PackManifest, PackName, PackPath, PackUrl, PackWord, Pipeline,
    SemVer, Tag, Version,
};
pub use interpolation::{Interpolated, PlaceholderRef, Segment};
pub use refs::{
    ArtefactRef, CallPath, CrossRunRef, FileRef, InputBinding, LocalRef, PackRef, ParamArg,
    ParamRef, ParamValue, Provider, SequenceInput, SettingRef,
};
pub use reserved::CONTROL_WORDS;
pub use scalar::{Duration, DurationUnit, ExitCode, ExitCodes, Name, Outcome, name_core};
pub use schema::{PinnedSchema, SchemaError, SchemaReference, Violation};
pub use trigger::{
    Author, Authors, CancelOn, CheckAction, CommentEvent, CommentIssue, CommentKind, CommentPr,
    CommentSubject, CommentTrigger, Concurrency, ConcurrencyPer, IssueTrigger, Limit, LimitPer,
    NonEmptyString, PrEvent, PrEventClass, PrSource, PrState, PrTrigger, Sender, Trigger,
    TriggerOn, Trust,
};

#[cfg(test)]
mod tests;
