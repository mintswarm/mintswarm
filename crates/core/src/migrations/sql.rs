//! The one lexical reading of migration SQL: statements split from a file's text, and each
//! statement's kind.
//!
//! The lexer removes comments, reduces string literals to their value and leaves dollar-quoted
//! bodies unread, so nothing inside them is ever seen as SQL: a literal's value is kept as data,
//! never read as SQL. It splits only on a `;` outside all of these, and
//! fails closed on text it cannot split safely: a `;` inside parentheses, a `BEGIN ATOMIC` body,
//! any mention of `standard_conforming_strings`, `set_config` or `pg_settings`, and a `SET`,
//! `RESET` or `DISCARD` of all but a few settings, since the lexer assumes the session's defaults.
//! Whitespace and identifier characters are Postgres's own classes. This file uses `std` only.

use std::error::Error;
use std::fmt;

/// One token of a statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    /// An unquoted keyword, identifier or number, folded to ASCII lower case.
    Word(String),
    /// A quoted identifier, `"…"` or `U&"…"`, as written between the quotes, with each doubled
    /// `""` read as one `"`.
    Quoted(String),
    /// A string literal of any form. A plain `'…'` literal keeps its value, with each doubled
    /// `''` read as one `'`; the `E`, `B`, `X`, `N` and `U&` forms are `None`, so their value is
    /// never read. The value is data, never SQL.
    Literal(Option<String>),
    /// A dollar-quoted body, `$tag$…$tag$`, unread.
    DollarBody,
    /// A positional parameter such as `$1`, with its digits.
    Param(String),
    /// Any other character, such as `(`, `,` or `.`.
    Symbol(char),
}

/// One statement of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    /// The line its first token is on, counted from 1.
    pub line: usize,
    /// Its source with comments removed and each whitespace run collapsed to one space, without
    /// the closing `;`.
    pub text: String,
    /// The byte range of its source in the file's text, from the start of its first token to the
    /// end of its last, without the closing `;`: the statement exactly as written.
    pub span: std::ops::Range<usize>,
    /// Its tokens, never empty.
    pub tokens: Vec<Token>,
}

/// Why a file's text cannot be split safely. Each error carries the line, counted from 1, where
/// the offending text starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexError {
    /// A `/*` comment is not closed.
    UnterminatedComment {
        /// The line of the opening `/*`.
        line: usize,
    },
    /// A string literal is not closed.
    UnterminatedLiteral {
        /// The line of the opening quote.
        line: usize,
    },
    /// A quoted identifier is not closed.
    UnterminatedQuotedIdentifier {
        /// The line of the opening quote.
        line: usize,
    },
    /// A dollar quote has no closing tag.
    UnterminatedDollarQuote {
        /// The line of the opening tag.
        line: usize,
    },
    /// A `BEGIN ATOMIC` body, whose `;` the lexer cannot tell from a statement's end.
    AtomicBody {
        /// The line of `atomic`.
        line: usize,
    },
    /// A `;` inside parentheses, such as a multi-action rule, which the lexer cannot tell from a
    /// statement's end.
    SemicolonInParentheses {
        /// The line of the `;`.
        line: usize,
    },
    /// A `SET`, `RESET` or `DISCARD` of all but a few settings, or a mention of `set_config`,
    /// `pg_settings` or `standard_conforming_strings`, which could make Postgres read text or names
    /// differently from the lexer and the reader.
    SessionSetting {
        /// The line of the statement or the mention.
        line: usize,
    },
    /// A `U&"…"` identifier with a backslash or followed by `UESCAPE`, whose escapes the lexer
    /// does not decode, so it could spell a name the lexer refuses.
    UnicodeEscapes {
        /// The line of the opening `U&`.
        line: usize,
    },
}

impl LexError {
    /// The line where the offending text starts, counted from 1.
    pub fn line(&self) -> usize {
        match self {
            Self::UnterminatedComment { line }
            | Self::UnterminatedLiteral { line }
            | Self::UnterminatedQuotedIdentifier { line }
            | Self::UnterminatedDollarQuote { line }
            | Self::AtomicBody { line }
            | Self::SemicolonInParentheses { line }
            | Self::SessionSetting { line }
            | Self::UnicodeEscapes { line } => *line,
        }
    }
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedComment { line } => {
                write!(f, "line {line}: the block comment is not closed")
            }
            Self::UnterminatedLiteral { line } => {
                write!(f, "line {line}: the string literal is not closed")
            }
            Self::UnterminatedQuotedIdentifier { line } => {
                write!(f, "line {line}: the quoted identifier is not closed")
            }
            Self::UnterminatedDollarQuote { line } => {
                write!(f, "line {line}: the dollar quote has no closing tag")
            }
            Self::AtomicBody { line } => write!(
                f,
                "line {line}: a BEGIN ATOMIC body cannot be split lexically; use a dollar-quoted body"
            ),
            Self::SemicolonInParentheses { line } => write!(
                f,
                "line {line}: a `;` inside parentheses cannot be split lexically; use one statement per action"
            ),
            Self::SessionSetting { line } => write!(
                f,
                "line {line}: the session settings must stay as they are, so a migration sets only lock_timeout, statement_timeout or constraints, and names neither standard_conforming_strings, set_config nor pg_settings"
            ),
            Self::UnicodeEscapes { line } => write!(
                f,
                "line {line}: a U&\"…\" identifier cannot use escapes or UESCAPE; write the name plainly"
            ),
        }
    }
}

impl Error for LexError {}

/// What a statement does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Anything that is neither data nor a grant: schema changes and unknown statements.
    Ddl,
    /// `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `COPY`, `SELECT`, `WITH`, `DO` or `CALL`, except a
    /// `SELECT` or `WITH` that creates a table with `INTO`, and one that [`writes_catalog`].
    Data,
    /// `GRANT`, `REVOKE`, `ALTER DEFAULT PRIVILEGES`, `CREATE SCHEMA` with a grant or revoke
    /// among its elements, any `CREATE ROLE`, `USER` or `GROUP` (a user mapping included), and
    /// `ALTER GROUP … ADD|DROP USER`.
    GrantOrRevoke,
}

/// The leading keywords of a data statement.
const DATA: &[&str] = &[
    "insert", "update", "delete", "merge", "copy", "select", "with", "do", "call",
];

/// The settings a migration may `SET` or `RESET`: none changes how text is read or where a name is.
const HARMLESS_SETTINGS: &[&str] = &["lock_timeout", "statement_timeout", "constraints"];

/// The word at `at`, if the token there is one.
pub(super) fn word_at(tokens: &[Token], at: usize) -> Option<&str> {
    match tokens.get(at) {
        Some(Token::Word(word)) => Some(word.as_str()),
        _ => None,
    }
}

/// Whether a statement may write a system catalog. It does when it names anything starting with
/// `pg_`, `pg_catalog` included, and either has an `insert`, `update`, `delete`, `merge` or `copy`
/// word anywhere, whatever its leading word, or is a `CREATE VIEW` or `CREATE RULE`. This fails
/// closed on writes run through `EXPLAIN ANALYZE`, `PREPARE`, a rule or an updatable view.
pub fn writes_catalog(statement: &Statement) -> bool {
    let tokens = &statement.tokens;
    let names_catalog = tokens.iter().any(
        |token| matches!(token, Token::Word(name) | Token::Quoted(name) if name.starts_with("pg_")),
    );
    let writes = tokens.iter().any(|token| {
        matches!(token, Token::Word(word)
            if matches!(word.as_str(), "insert" | "update" | "delete" | "merge" | "copy"))
    });
    let modifiers = [
        "or",
        "replace",
        "temp",
        "temporary",
        "local",
        "global",
        "recursive",
    ];
    let view_or_rule = word_at(tokens, 0) == Some("create")
        && (1..tokens.len())
            .map(|at| word_at(tokens, at))
            .find(|word| !word.is_some_and(|word| modifiers.contains(&word)))
            .flatten()
            .is_some_and(|class| matches!(class, "view" | "rule"));
    names_catalog && (writes || view_or_rule)
}

/// Classifies a statement by its leading keywords. Data and grants are closed lists, so anything
/// else, an unknown keyword included, is DDL.
///
/// A `SELECT` with any `into` is DDL, since `SELECT … INTO` creates a table. So is a `WITH` with an
/// `into` other than in an `insert into` or `merge into` that starts a CTE body, directly after its
/// `(`, or the main statement: the first word at depth 0 after a `)` that can start one, unless a
/// `search` or `cycle` word at depth 0 makes that unsure. A
/// `CREATE SCHEMA` with any `grant` or `revoke` word is a grant: both words are reserved, so they
/// cannot be unquoted names.
pub fn classify(statement: &Statement) -> Kind {
    let tokens = &statement.tokens;
    let word = |at: usize| word_at(tokens, at);
    let any = |found: &dyn Fn(usize, &str) -> bool| {
        (0..tokens.len()).any(|at| word(at).is_some_and(|next| found(at, next)))
    };
    let (mut depth, mut main, mut searched) = (0usize, None, false);
    for at in 0..tokens.len() {
        match tokens[at] {
            Token::Symbol('(') => depth += 1,
            Token::Symbol(')') => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth > 0 {
            continue;
        }
        searched |= matches!(word(at), Some("search" | "cycle"));
        if main.is_none()
            && at > 0
            && tokens[at - 1] == Token::Symbol(')')
            && matches!(word(at), Some(first) if DATA.contains(&first) || first == "values")
        {
            main = Some(at);
        }
    }
    // After a SEARCH or CYCLE clause the main statement follows a word, so none is exempt.
    let main = main.filter(|_| !searched);
    let exempt = |at: usize| {
        at >= 2
            && matches!(word(at - 1), Some("insert" | "merge"))
            && (tokens[at - 2] == Token::Symbol('(') || main == Some(at - 1))
    };
    match word(0) {
        Some("select") if any(&|_, next| next == "into") => Kind::Ddl,
        Some("with") if any(&|at, next| next == "into" && !exempt(at)) => Kind::Ddl,
        Some(first) if DATA.contains(&first) && !writes_catalog(statement) => Kind::Data,
        Some("create")
            if word(1) == Some("schema") && any(&|_, next| matches!(next, "grant" | "revoke")) =>
        {
            Kind::GrantOrRevoke
        }
        Some("create") if matches!(word(1), Some("role" | "user" | "group")) => Kind::GrantOrRevoke,
        Some("alter")
            if word(1) == Some("group")
                && matches!(word(3), Some("add" | "drop"))
                && word(4) == Some("user") =>
        {
            Kind::GrantOrRevoke
        }
        Some("grant" | "revoke") => Kind::GrantOrRevoke,
        Some("alter") if word(1) == Some("default") && word(2) == Some("privileges") => {
            Kind::GrantOrRevoke
        }
        _ => Kind::Ddl,
    }
}

/// Splits a file's text into its statements, in order. Empty statements are dropped, and text
/// after the last `;` is a statement. A `SET`, `RESET` or `DISCARD` statement of a setting not in
/// [`HARMLESS_SETTINGS`] is refused; a function's `SET` clause is no statement of its own.
pub fn split(text: &str) -> Result<Vec<Statement>, LexError> {
    let mut lexer = Lexer {
        chars: text.chars().collect(),
        offsets: text
            .char_indices()
            .map(|(offset, _)| offset)
            .chain([text.len()])
            .collect(),
        at: 0,
        line: 1,
    };
    let mut statements = Vec::new();
    let mut current = Building::default();
    loop {
        let gap = lexer.skip_gap()?;
        let Some(next) = lexer.peek(0) else {
            break;
        };
        if next == ';' {
            if current.depth > 0 {
                return Err(LexError::SemicolonInParentheses { line: lexer.line });
            }
            lexer.bump();
            current.finish(&mut statements, &lexer.offsets);
            continue;
        }
        let line = lexer.line;
        let start = lexer.at;
        let token = lexer.token()?;
        let raw: String = lexer.chars[start..lexer.at].iter().collect();
        current.push(token, &raw, line, gap, start..lexer.at)?;
    }
    current.finish(&mut statements, &lexer.offsets);
    let changes = |statement: &&Statement| {
        let word = |at: usize| word_at(&statement.tokens, at).unwrap_or_default();
        let target = word(1 + usize::from(matches!(word(1), "session" | "local")));
        matches!(word(0), "set" | "reset" | "discard") && !HARMLESS_SETTINGS.contains(&target)
    };
    match statements.iter().find(changes) {
        Some(set) => Err(LexError::SessionSetting { line: set.line }),
        None => Ok(statements),
    }
}

/// The statement being read.
#[derive(Default)]
struct Building {
    line: usize,
    /// The parenthesis depth, never below 0.
    depth: usize,
    /// The char index where its first token starts.
    start: usize,
    /// The char index where its last token ends.
    end: usize,
    text: String,
    tokens: Vec<Token>,
}

impl Building {
    /// Adds a token, refusing `begin` directly followed by `atomic`, and any word or quoted
    /// identifier `standard_conforming_strings`, `set_config` or `pg_settings`, in any case.
    /// `chars` is the token's range of char indices.
    fn push(
        &mut self,
        token: Token,
        raw: &str,
        line: usize,
        gap: bool,
        chars: std::ops::Range<usize>,
    ) -> Result<(), LexError> {
        if matches!(&token, Token::Word(word) if word == "atomic")
            && matches!(self.tokens.last(), Some(Token::Word(word)) if word == "begin")
        {
            return Err(LexError::AtomicBody { line });
        }
        if matches!(&token, Token::Word(word) | Token::Quoted(word)
            if ["standard_conforming_strings", "set_config", "pg_settings"]
                .iter()
                .any(|name| word.eq_ignore_ascii_case(name)))
        {
            return Err(LexError::SessionSetting { line });
        }
        match token {
            Token::Symbol('(') => self.depth += 1,
            Token::Symbol(')') => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        if self.tokens.is_empty() {
            self.line = line;
            self.start = chars.start;
        } else if gap {
            self.text.push(' ');
        }
        self.text.push_str(raw);
        self.tokens.push(token);
        self.end = chars.end;
        Ok(())
    }

    /// Ends the statement, keeping it when it has a token. `offsets` maps each char index of the
    /// text, and its end, to a byte offset.
    fn finish(&mut self, statements: &mut Vec<Statement>, offsets: &[usize]) {
        let building = std::mem::take(self);
        if !building.tokens.is_empty() {
            statements.push(Statement {
                line: building.line,
                text: building
                    .text
                    .split(is_space)
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" "),
                span: offsets[building.start]..offsets[building.end],
                tokens: building.tokens,
            });
        }
    }
}

/// A cursor over a file's characters that counts lines.
struct Lexer {
    chars: Vec<char>,
    /// The byte offset of each char in the text, and the text's length at the end.
    offsets: Vec<usize>,
    at: usize,
    line: usize,
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    /// Moves past one character, counting a line end: `\n`, or a `\r` not followed by one.
    fn bump(&mut self) -> Option<char> {
        let next = self.peek(0)?;
        if next == '\n' || (next == '\r' && self.peek(1) != Some('\n')) {
            self.line += 1;
        }
        self.at += 1;
        Some(next)
    }

    fn bump_by(&mut self, count: usize) {
        for _ in 0..count {
            self.bump();
        }
    }

    /// Skips whitespace and comments, a line comment ending at `\n` or `\r` as in Postgres, and
    /// says whether there were any.
    fn skip_gap(&mut self) -> Result<bool, LexError> {
        let mut gap = false;
        loop {
            match (self.peek(0), self.peek(1)) {
                (Some(next), _) if is_space(next) => {
                    self.bump();
                }
                (Some('-'), Some('-')) => {
                    while self
                        .peek(0)
                        .is_some_and(|next| next != '\n' && next != '\r')
                    {
                        self.bump();
                    }
                }
                (Some('/'), Some('*')) => self.block_comment()?,
                _ => return Ok(gap),
            }
            gap = true;
        }
    }

    /// Skips a `/* */` comment, which nests.
    fn block_comment(&mut self) -> Result<(), LexError> {
        let line = self.line;
        self.bump_by(2);
        let mut depth = 1usize;
        while depth > 0 {
            match (self.peek(0), self.peek(1)) {
                (None, _) => return Err(LexError::UnterminatedComment { line }),
                (Some('/'), Some('*')) => {
                    self.bump_by(2);
                    depth += 1;
                }
                (Some('*'), Some('/')) => {
                    self.bump_by(2);
                    depth -= 1;
                }
                _ => {
                    self.bump();
                }
            }
        }
        Ok(())
    }

    /// Reads the token at the cursor, which is not whitespace, a comment or `;`.
    fn token(&mut self) -> Result<Token, LexError> {
        let line = self.line;
        let first = self.peek(0).unwrap_or(' ');
        let second = self.peek(1);
        let third = self.peek(2);
        match (first, second, third) {
            ('\'', _, _) => {
                self.bump();
                self.literal(line, false)
                    .map(|value| Token::Literal(Some(value)))
            }
            ('e' | 'E', Some('\''), _) => {
                self.bump_by(2);
                self.literal(line, true).map(|_| Token::Literal(None))
            }
            ('b' | 'B' | 'x' | 'X' | 'n' | 'N', Some('\''), _) => {
                self.bump_by(2);
                self.literal(line, false).map(|_| Token::Literal(None))
            }
            ('u' | 'U', Some('&'), Some('\'')) => {
                self.bump_by(3);
                self.literal(line, false).map(|_| Token::Literal(None))
            }
            ('u' | 'U', Some('&'), Some('"')) => {
                self.bump_by(3);
                let token = self.quoted(line)?;
                let (at, after) = (self.at, self.line);
                let uescape = self.skip_gap().is_ok() && {
                    let next: String = self.chars[self.at..].iter().take(8).collect();
                    let next = next.to_ascii_lowercase();
                    next.starts_with("uescape") && !next[7..].starts_with(is_word_start)
                };
                (self.at, self.line) = (at, after);
                match token {
                    Token::Quoted(name) if !uescape && !name.contains('\\') => {
                        Ok(Token::Quoted(name))
                    }
                    _ => Err(LexError::UnicodeEscapes { line }),
                }
            }
            ('"', _, _) => {
                self.bump();
                self.quoted(line)
            }
            ('$', _, _) => self.dollar(line),
            (first, _, _) if is_word_start(first) => {
                // A number ends before `$`, as Postgres's own lexer ends it; an identifier does not.
                let dollar = !first.is_ascii_digit();
                let mut word = String::new();
                while let Some(next) = self
                    .peek(0)
                    .filter(|next| is_word_start(*next) || (dollar && *next == '$'))
                {
                    word.push(next.to_ascii_lowercase());
                    self.bump();
                }
                Ok(Token::Word(word))
            }
            (first, _, _) => {
                self.bump();
                Ok(Token::Symbol(first))
            }
        }
    }

    /// Reads a string literal after its opening quote and gives the characters between the
    /// quotes. A doubled `''` is a quote, and with `escapes` a backslash escapes the next
    /// character, so the characters are the literal's value only without `escapes`.
    fn literal(&mut self, line: usize, escapes: bool) -> Result<String, LexError> {
        let mut value = String::new();
        loop {
            match self.bump() {
                None => return Err(LexError::UnterminatedLiteral { line }),
                Some('\\') if escapes => {
                    if self.bump().is_none() {
                        return Err(LexError::UnterminatedLiteral { line });
                    }
                }
                Some('\'') if self.peek(0) == Some('\'') => {
                    self.bump();
                    value.push('\'');
                }
                Some('\'') => return Ok(value),
                Some(next) => value.push(next),
            }
        }
    }

    /// Reads a quoted identifier after its opening quote. A doubled `""` is a quote.
    fn quoted(&mut self, line: usize) -> Result<Token, LexError> {
        let mut name = String::new();
        loop {
            match self.bump() {
                None => return Err(LexError::UnterminatedQuotedIdentifier { line }),
                Some('"') if self.peek(0) == Some('"') => {
                    self.bump();
                    name.push('"');
                }
                Some('"') => return Ok(Token::Quoted(name)),
                Some(next) => name.push(next),
            }
        }
    }

    /// Reads a token starting with `$`: a parameter, a dollar-quoted body, or a lone symbol.
    fn dollar(&mut self, line: usize) -> Result<Token, LexError> {
        if self.peek(1).is_some_and(|next| next.is_ascii_digit()) {
            self.bump();
            let mut digits = String::new();
            while let Some(next) = self.peek(0).filter(char::is_ascii_digit) {
                digits.push(next);
                self.bump();
            }
            return Ok(Token::Param(digits));
        }
        let mut end = self.at + 1;
        while self.chars.get(end).is_some_and(|next| is_tag_char(*next)) {
            end += 1;
        }
        if self.chars.get(end) != Some(&'$') {
            self.bump();
            return Ok(Token::Symbol('$'));
        }
        let tag: Vec<char> = self.chars[self.at..=end].to_vec();
        self.bump_by(tag.len());
        loop {
            if self.chars[self.at..].starts_with(&tag) {
                self.bump_by(tag.len());
                return Ok(Token::DollarBody);
            }
            if self.bump().is_none() {
                return Err(LexError::UnterminatedDollarQuote { line });
            }
        }
    }
}

/// Whether a character is whitespace to Postgres: space, tab, newline, carriage return, form
/// feed or vertical tab, and nothing else.
fn is_space(next: char) -> bool {
    matches!(next, ' ' | '\t' | '\n' | '\r' | '\x0c' | '\x0b')
}

/// Whether a character is an identifier letter to Postgres: an ASCII letter, `_`, or any
/// non-ASCII character.
fn is_ident_letter(next: char) -> bool {
    next.is_ascii_alphabetic() || next == '_' || !next.is_ascii()
}

/// Whether a character starts an unquoted word: an identifier letter, or a digit, so that a
/// number is a word too.
fn is_word_start(next: char) -> bool {
    is_ident_letter(next) || next.is_ascii_digit()
}

/// Whether a character continues a dollar-quote tag after its first: an identifier letter or a
/// digit. A leading digit never gets here, since `$` and a digit is a parameter.
fn is_tag_char(next: char) -> bool {
    is_word_start(next)
}
