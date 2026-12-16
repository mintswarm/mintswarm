//! Shell matchers: a command prefix, or an exact command, of literal tokens.

use std::fmt;

use super::lexer::{SimpleCommand, SymbolKind, Unclassified, Word, scan};
use super::{BadMatcher, ShellCommands};

/// A matcher of the `shell` capability. Allowing and denying have rules of their own: an allow
/// must know all a command does, and a deny any part of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShellMatcher {
    /// Never empty.
    tokens: Vec<String>,
    exact: bool,
}

impl ShellMatcher {
    /// Reads the text of a matcher: tokens separated by spaces and tabs, quoted as in a shell.
    /// Every token is literal, so a matcher may hold what the lexer refuses in a command, such
    /// as `sudo`.
    ///
    /// # Errors
    ///
    /// The first thing that is not a literal token, or that there is no token.
    pub fn parse(text: &str, exact: bool) -> Result<ShellMatcher, BadMatcher> {
        let scan = scan(text).map_err(|reason| match reason {
            Unclassified::ControlCharacter => BadMatcher::ControlCharacter,
            Unclassified::Expansion => BadMatcher::Expansion,
            _ => BadMatcher::Unfinished,
        })?;
        if scan.continuations {
            return Err(BadMatcher::Continuation);
        }
        let mut tokens = Vec::new();
        let mut token: Option<String> = None;
        for symbol in &scan.symbols {
            match symbol.kind {
                SymbolKind::Plain(' ' | '\t') => tokens.extend(token.take()),
                SymbolKind::Plain('*' | '?' | '[') => return Err(BadMatcher::Glob),
                SymbolKind::Plain(
                    '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' | '{' | '}' | '!',
                ) => return Err(BadMatcher::Operator),
                SymbolKind::Quotes => _ = token.get_or_insert_default(),
                SymbolKind::Plain(c) | SymbolKind::Quoted(c) => {
                    token.get_or_insert_default().push(c);
                }
            }
        }
        tokens.extend(token);
        ShellMatcher::from_tokens(tokens, exact)
    }

    /// The matcher of literal `tokens`, such as a classified command's argv.
    ///
    /// # Errors
    ///
    /// [`BadMatcher::Empty`] without a token, and [`BadMatcher::ControlCharacter`] for a control
    /// character other than a tab or a newline.
    pub fn from_tokens(tokens: Vec<String>, exact: bool) -> Result<ShellMatcher, BadMatcher> {
        if tokens.is_empty() {
            return Err(BadMatcher::Empty);
        }
        let refused = |c: char| c.is_control() && !matches!(c, '\t' | '\n');
        if tokens.iter().any(|token| token.contains(refused)) {
            return Err(BadMatcher::ControlCharacter);
        }
        Ok(ShellMatcher { tokens, exact })
    }

    /// The literal tokens, never empty.
    pub fn tokens(&self) -> &[String] {
        &self.tokens
    }

    /// Whether the matcher matches whole commands only.
    pub fn is_exact(&self) -> bool {
        self.exact
    }

    /// Whether an allow with this matcher allows `commands`: exactly one simple command that
    /// matches, with no redirection and no unquoted glob character in any word.
    pub fn allows(&self, commands: &ShellCommands) -> bool {
        match commands.as_slice() {
            [command] => {
                command.redirections().is_empty()
                    && !command.has_unquoted_glob()
                    && self.matches(command)
            }
            _ => false,
        }
    }

    /// Whether a deny with this matcher denies `commands`: any simple command matches, whatever
    /// its redirections and the words after a prefix's tokens.
    pub fn denies(&self, commands: &ShellCommands) -> bool {
        commands
            .as_slice()
            .iter()
            .any(|command| self.matches(command))
    }

    /// Whether the argv starts with the tokens, or equals them for an exact matcher. A word with
    /// an unquoted glob character equals no token.
    fn matches(&self, command: &SimpleCommand) -> bool {
        let words = command.words();
        let equals = |(token, word): (&String, &Word)| {
            !word.has_unquoted_glob() && word.text() == token.as_str()
        };
        words.len() >= self.tokens.len()
            && (!self.exact || words.len() == self.tokens.len())
            && self.tokens.iter().zip(words).all(equals)
    }

    /// Whether every use `other` matches is matched by this matcher.
    pub fn covers(&self, other: &ShellMatcher) -> bool {
        if self.exact {
            self == other
        } else {
            other.tokens.starts_with(&self.tokens)
        }
    }

    /// Whether some use is matched by both, which holds exactly when one covers the other.
    pub fn overlaps(&self, other: &ShellMatcher) -> bool {
        self.covers(other) || other.covers(self)
    }
}

/// The canonical form, which reads back to the same tokens. It does not say whether the matcher
/// is exact.
impl fmt::Display for ShellMatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, token) in self.tokens.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            let bare = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
            if !token.is_empty() && token.chars().all(bare) {
                f.write_str(token)?;
            } else {
                write!(f, "'{}'", token.replace('\'', r"'\''"))?;
            }
        }
        Ok(())
    }
}
