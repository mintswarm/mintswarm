//! The runner's typosquat reference list, `defaults/dependencies/popular-names.json`, embedded
//! at build time.
//!
//! The rule in `tool::dependencies::typosquat` applies it. The list comes from
//! [`POPULAR_NAMES`] only: nothing here reads a file or runs a process.

use std::sync::LazyLock;

use crate::tool::dependencies::typosquat::{NamesError, PopularNames};

/// The text of `defaults/dependencies/popular-names.json`.
pub const POPULAR_NAMES: &str = include_str!("../../../defaults/dependencies/popular-names.json");

/// The embedded list, parsed on first use.
static EMBEDDED: LazyLock<Result<PopularNames, NamesError>> =
    LazyLock::new(|| PopularNames::parse(POPULAR_NAMES));

/// The list embedded from [`POPULAR_NAMES`], or why it cannot be used.
pub fn embedded() -> Result<&'static PopularNames, NamesError> {
    EMBEDDED.as_ref().map_err(Clone::clone)
}

#[cfg(test)]
mod tests;
