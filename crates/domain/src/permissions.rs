//! Agent capabilities, and the matchers that say which of their uses a permission rule covers,
//! described in `docs/architecture/permissions.md`.
//!
//! A shell command is first read by [`lex`] into simple commands or [`Unclassified`], and a
//! [`ShellMatcher`] takes only what was read. A [`PathGlob`] matches a [`WorktreePath`].

mod glob;
mod lexer;
mod matcher;
mod shell;

pub use glob::{PathGlob, WorktreePath};
pub use lexer::{
    Redirection, RedirectionOperator, ShellCommands, SimpleCommand, Unclassified, Word, lex,
};
pub use matcher::{BadMatcher, Matcher};
pub use shell::ShellMatcher;

use crate::names::named_enum;

named_enum! {
    /// A kind of action a pipeline agent may take. The runner maps each one to the harness's
    /// tools.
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
