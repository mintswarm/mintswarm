//! What a decision takes: the tool call, the harness's values and the work item's rules.

use std::collections::BTreeMap;
use std::fmt;

use super::{
    Capability, Effect, Redirection, ShellCommands, ShellMatcher, SimpleCommand, Unclassified,
    Word, WorktreePath, lex,
};
use crate::digest::sha256_hex;

/// An absolute, normalised path whose symlinks are resolved. Only the form is checked here:
/// resolving is the caller's duty, and so is giving each existing part the spelling stored on
/// disk, because paths are compared in their exact letter case.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResolvedPath {
    /// The path without its leading `/`.
    below_root: WorktreePath,
}

impl ResolvedPath {
    /// Reads `path`; `None` when it is relative or not normalised: a trailing `/`, an empty
    /// segment, or a `.` or `..` segment.
    pub fn parse(path: &str) -> Option<ResolvedPath> {
        let below_root = WorktreePath::parse(path.strip_prefix('/')?)?;
        Some(ResolvedPath { below_root })
    }

    /// The path relative to `directory`, the empty path for the directory itself; `None` when it
    /// lies outside.
    pub fn relative_to(&self, directory: &ResolvedPath) -> Option<WorktreePath> {
        let (path, directory) = (self.below_root.as_str(), directory.below_root.as_str());
        if directory.is_empty() {
            return Some(self.below_root.clone());
        }
        let rest = path.strip_prefix(directory)?;
        if rest.is_empty() {
            return WorktreePath::parse(rest);
        }
        WorktreePath::parse(rest.strip_prefix('/')?)
    }

    /// Whether the path is `directory` or lies below it.
    pub fn is_within(&self, directory: &ResolvedPath) -> bool {
        self.relative_to(directory).is_some()
    }
}

impl fmt::Display for ResolvedPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/{}", self.below_root.as_str())
    }
}

/// One tool call, before it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    /// The tool's name as the harness gives it.
    pub tool: String,
    /// What the tool is to act on.
    pub input: ToolInput,
}

/// The part of a tool's input a decision needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolInput {
    /// The file a `read` or `edit` tool names.
    Path(ResolvedPath),
    /// What a `search` tool looks through.
    Search(SearchUse),
    /// The command a `shell` tool runs.
    Shell(ShellUse),
    /// Any other input, and one that cannot be read or whose path cannot be resolved. A tool of
    /// a capability is denied with it.
    Other,
}

/// A search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchUse {
    /// The directory or file searched.
    pub root: ResolvedPath,
    /// `Glob`'s `pattern` or `Grep`'s `glob`, never `Grep`'s regular expression.
    pub glob: Option<String>,
}

/// The sha256 of a raw command, in lower-case hex.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommandDigest(String);

impl CommandDigest {
    /// The digest of `raw`, the command exactly as the tool call gives it.
    pub fn of(raw: &str) -> CommandDigest {
        CommandDigest(sha256_hex(raw.as_bytes()))
    }

    /// Reads a digest; `None` unless it is 64 lower-case hex digits.
    pub fn parse(hex: &str) -> Option<CommandDigest> {
        let digits = hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        digits.then(|| CommandDigest(hex.to_owned()))
    }

    /// The hex digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What is known of a command's words. For a command received from elsewhere,
/// [`received_command`] is the only way to its [`ShellCommands`]: it keeps the mark of an
/// unquoted glob character, without which an allow could match more than a person saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandReading {
    /// The simple commands.
    Commands(ShellCommands),
    /// The command is not read as simple commands, so no matcher matches it.
    Unclassified(Unclassified),
    /// The command was redacted before it was received, so no matcher can judge it.
    Redacted,
}

/// A shell command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellUse {
    /// The digest of the raw, unredacted command.
    pub digest: CommandDigest,
    /// What is known of its words.
    pub reading: CommandReading,
}

impl ShellUse {
    /// Reads a raw command.
    pub fn read(raw: &str) -> ShellUse {
        ShellUse {
            digest: CommandDigest::of(raw),
            reading: match lex(raw) {
                Ok(commands) => CommandReading::Commands(commands),
                Err(reason) => CommandReading::Unclassified(reason),
            },
        }
    }
}

/// A simple command as a permission request carries it; `None` without a word. The request says
/// only whether some word holds an unquoted glob character, so then every word is marked, and no
/// prefix or exact allow matches the command.
pub fn received_command(
    argv: Vec<String>,
    redirections: Vec<Redirection>,
    unquoted_glob: bool,
) -> Option<SimpleCommand> {
    let words = argv
        .into_iter()
        .map(|text| Word::new(text, unquoted_glob))
        .collect();
    SimpleCommand::new(words, redirections)
}

/// What a decision needs to know of the harness. Its paths must be resolved like the call's, or
/// `/tmp` and `/private/tmp` do not compare equal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Harness {
    /// The capability of each tool, by the tool's name. A tool missing here is denied, unless
    /// [`Policy::decide`](super::Policy::decide) always allows it.
    pub tools: BTreeMap<String, Capability>,
    /// The directories the harness writes tool output to: readable, never editable.
    pub output_directories: Vec<ResolvedPath>,
    /// The files that hold the harness's credentials. They must lie outside the worktree: a
    /// search from a directory above one is denied.
    pub credential_files: Vec<ResolvedPath>,
}

/// A shell rule a person added by answering a permission request. It holds for one agent of one
/// work item; the caller passes only those of the asking agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemRule {
    /// Whether it allows or denies.
    pub effect: Effect,
    /// What it matches.
    pub target: ItemRuleTarget,
    /// The person's message for the agent; set only on a deny.
    pub message: Option<String>,
}

/// What an item rule matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemRuleTarget {
    /// The commands a prefix or an exact matcher matches.
    Matcher(ShellMatcher),
    /// The one raw command with this digest.
    Raw(CommandDigest),
}
