//! The shell parser of the raw-allow test: reads the text of an unclassified command into lists,
//! pipelines, subshells, groups and simple commands, as bash and zsh both read it.
//!
//! Like the lexer it never guesses. Its safety rests on refusing what it does not read: a form
//! the two shells read differently, one that can run code the tree cannot show, or text that does
//! not parse is a [`ParseRefusal`]. Every command and process substitution is parsed in its turn
//! and kept in the tree, so that a walk of the tree reaches every command the text can run. It
//! assumes the shells' default options, and no alias or function that replaces a command name.

mod word;

pub use word::{Arg, Part, Word};

use super::lexer::RESERVED;
use crate::names::named_enum;

/// The deepest nesting of substitutions, subshells and groups the parser reads.
const MAX_DEPTH: usize = 8;

named_enum! {
    /// Why the parser does not read a command.
    pub enum ParseRefusal {
        /// The text does not parse: an unfinished quote or substitution, a lone final backslash,
        /// an operator without its command, a redirection without its target, an empty subshell
        /// or group, or a here-document without its body.
        Malformed => "malformed command",
        /// A control character other than a tab or a newline, quoted or not.
        ControlCharacter => "control character",
        /// A `$'…'` whose decoding holds a NUL or a control character other than a tab or a
        /// newline.
        AnsiCControl => "control character in an ANSI-C string",
        /// A `$'…'` escape the two shells may decode differently: one they do not both know, an
        /// octal escape with a leading zero, or one that gives no single ASCII or Unicode
        /// character.
        AnsiCEscape => "ANSI-C escape",
        /// Redirections with no command word.
        NoCommandWord => "no command word",
        /// An unquoted reserved word in command position.
        ReservedWord => "reserved word",
        /// `!` at a pipeline's start, or before a redirection target.
        Bang => "exclamation mark",
        /// `[[`, `((` or `$[`, or arithmetic beyond digits, spaces and `+ - * / % ( )`.
        Arithmetic => "arithmetic or conditional command",
        /// An unquoted `(` or `)` inside a word, or after a command's words.
        Parenthesis => "parenthesis",
        /// An unquoted `{` or `}` standing alone as an argument.
        GroupBrace => "brace word",
        /// An unquoted `[` in a word in command position or among the assignments.
        Subscript => "subscript",
        /// An unquoted `#` at a word's start.
        Comment => "comment",
        /// `$"…"`, a `$` before a character it does not expand in both shells, or `$name[`.
        DollarForm => "dollar form",
        /// A `${…}` whose body is not a name, digits or a special parameter.
        BraceParameter => "parameter expansion",
        /// `>&-` or `<&-` with text glued after the `-`.
        ClosedDescriptor => "text after a closed descriptor",
        /// A number before a redirection that bash and zsh do not both read as its descriptor.
        AmbiguousDescriptor => "ambiguous descriptor",
        /// A continuation inside an operator, or between a descriptor and its redirection.
        SplitOperator => "split operator",
        /// `<` with digits, `-`, digits and `>`, zsh's numeric glob.
        NumericGlob => "numeric glob",
        /// More than eight levels of substitution, subshell or group.
        DeepNesting => "deep nesting",
    }
}

impl std::error::Error for ParseRefusal {}

/// A parsed command line: its pipelines in order. `;`, `&`, `&&`, `||` and newlines all separate
/// pipelines, since any of them may run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Script {
    pipelines: Vec<Pipeline>,
}

impl Script {
    /// The pipelines, in order; empty only for an empty substitution.
    pub fn pipelines(&self) -> &[Pipeline] {
        &self.pipelines
    }
}

/// Commands joined by `|` or `|&`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pipeline {
    commands: Vec<Command>,
}

impl Pipeline {
    /// The commands, in order, never empty.
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }
}

/// One command of a pipeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// A simple command: assignments, words and redirections. It has a word or an assignment.
    Simple {
        /// The assignments before the command word.
        assignments: Vec<Assignment>,
        /// The command word and its arguments.
        words: Vec<Word>,
        /// The redirections, in order.
        redirections: Vec<Redirection>,
    },
    /// `( … )`.
    Subshell {
        /// What runs in the subshell, never empty.
        script: Script,
        /// The redirections after `)`.
        redirections: Vec<Redirection>,
    },
    /// `{ …; }`.
    Group {
        /// What runs in the group, never empty.
        script: Script,
        /// The redirections after `}`.
        redirections: Vec<Redirection>,
    },
}

/// An assignment before a command word, `name=value` or `name+=value`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    /// The variable's name.
    pub name: String,
    /// The value, possibly empty.
    pub value: Word,
}

/// A redirection operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectOperator {
    /// `<`.
    Input,
    /// `>`.
    Output,
    /// `>>`.
    Append,
    /// `<&`.
    DuplicateInput,
    /// `>&`.
    DuplicateOutput,
    /// `<>`.
    ReadWrite,
    /// `>|`.
    Clobber,
    /// `&>`.
    Both,
    /// `&>>`.
    AppendBoth,
    /// `<<`.
    HereDocument,
    /// `<<-`, which strips leading tabs.
    HereDocumentStripped,
    /// `<<<`.
    HereString,
}

/// A redirection: its operator, its descriptor and its target word. A here-string's word is its
/// target word; a here-document's target is its delimiter, and its body is kept beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirection {
    /// The descriptor written before the operator.
    pub fd: Option<u32>,
    /// The operator.
    pub operator: RedirectOperator,
    /// The target word.
    pub target: Word,
    /// A here-document's body: one literal part for a quoted delimiter, and for an unquoted one
    /// the parts of its text, read as a double-quoted word is read.
    pub here_document: Option<Word>,
    /// The body's place among the parser's bodies until it is read.
    slot: Option<usize>,
}

/// Reads `text`, the raw text of an unclassified command, as bash and zsh both read it.
///
/// # Errors
///
/// Why the text is not read, whenever that is in doubt. When several reasons hold, any one of
/// them is given.
pub fn parse(text: &str) -> Result<Script, ParseRefusal> {
    Parser::new(text, 0)?.top()
}

/// Where a script ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// At the end of the text.
    Text,
    /// At an unmatched `)`.
    Paren,
    /// At a `}` word in command position.
    Brace,
}

/// A here-document whose body is still to be read, after the next newline.
struct Pending {
    delimiter: String,
    strip_tabs: bool,
    quoted: bool,
    depth: usize,
    slot: usize,
}

/// The parser's state: the text, where it stands and the here-documents it owes.
struct Parser {
    chars: Vec<char>,
    at: usize,
    depth: usize,
    pending: Vec<Pending>,
    bodies: Vec<Option<Word>>,
}

/// Whether `c` ends an unquoted word.
fn ends_word(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')'
    )
}

impl Parser {
    fn new(text: &str, depth: usize) -> Result<Parser, ParseRefusal> {
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
        {
            return Err(ParseRefusal::ControlCharacter);
        }
        Ok(Parser {
            chars: text.chars().collect(),
            at: 0,
            depth,
            pending: Vec::new(),
            bodies: Vec::new(),
        })
    }

    /// Reads the whole text as a command line, with its here-documents.
    fn top(self) -> Result<Script, ParseRefusal> {
        self.finish(false)
    }

    /// Reads the whole text as a backtick substitution's script, which may be empty.
    fn inner(self) -> Result<Script, ParseRefusal> {
        self.finish(true)
    }

    fn finish(mut self, may_be_empty: bool) -> Result<Script, ParseRefusal> {
        let mut script = self.script(End::Text)?;
        if (script.pipelines.is_empty() && !may_be_empty) || !self.pending.is_empty() {
            return Err(ParseRefusal::Malformed);
        }
        self.fill_script(&mut script)?;
        Ok(script)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.at + offset).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    /// Whether a backslash-newline stands at `at`.
    fn continuation_at(&self, at: usize) -> bool {
        self.chars.get(at) == Some(&'\\') && self.chars.get(at + 1) == Some(&'\n')
    }

    /// Refuses a continuation right here that splits an operator: one followed by a character of
    /// `joins`.
    fn split_check(&self, joins: &str) -> Result<(), ParseRefusal> {
        let mut at = self.at;
        if !self.continuation_at(at) {
            return Ok(());
        }
        while self.continuation_at(at) {
            at += 2;
        }
        match self.chars.get(at) {
            Some(c) if joins.contains(*c) => Err(ParseRefusal::SplitOperator),
            _ => Ok(()),
        }
    }

    /// Skips spaces, tabs and continuations.
    fn skip_blanks(&mut self) {
        loop {
            match self.peek() {
                Some(' ' | '\t') => self.at += 1,
                _ if self.continuation_at(self.at) => self.at += 2,
                _ => return,
            }
        }
    }

    /// Skips blanks and newlines, reading the here-documents each newline brings.
    fn skip_lines(&mut self) -> Result<(), ParseRefusal> {
        loop {
            self.skip_blanks();
            if self.peek() != Some('\n') {
                return Ok(());
            }
            self.newline()?;
        }
    }

    /// Enters a nested level.
    fn enter(&mut self) -> Result<(), ParseRefusal> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ParseRefusal::DeepNesting);
        }
        Ok(())
    }

    /// Leaves a nested level, which must owe no here-document.
    fn leave(&mut self) -> Result<(), ParseRefusal> {
        if self
            .pending
            .iter()
            .any(|pending| pending.depth >= self.depth)
        {
            return Err(ParseRefusal::Malformed);
        }
        self.depth -= 1;
        Ok(())
    }

    /// Consumes a newline token and reads the bodies of the here-documents it ends the line of.
    fn newline(&mut self) -> Result<(), ParseRefusal> {
        self.at += 1;
        if self
            .pending
            .iter()
            .any(|pending| pending.depth != self.depth)
        {
            return Err(ParseRefusal::Malformed);
        }
        for pending in std::mem::take(&mut self.pending) {
            let body = self.here_body(&pending)?;
            self.bodies[pending.slot] = Some(body);
        }
        Ok(())
    }

    /// Reads one here-document's lines up to its delimiter line.
    fn here_body(&mut self, pending: &Pending) -> Result<Word, ParseRefusal> {
        let mut lines: Vec<String> = Vec::new();
        loop {
            if self.at >= self.chars.len() {
                return Err(ParseRefusal::Malformed);
            }
            let start = self.at;
            while self.peek().is_some_and(|c| c != '\n') {
                self.at += 1;
            }
            let raw: String = self.chars[start..self.at].iter().collect();
            if self.peek() == Some('\n') {
                self.at += 1;
            }
            let line = if pending.strip_tabs {
                raw.trim_start_matches('\t').to_owned()
            } else {
                raw
            };
            if line == pending.delimiter {
                // A continuation before the delimiter line may join the two in one shell only.
                let continued = lines.last().is_some_and(|last| last.ends_with('\\'));
                if continued && !pending.quoted {
                    return Err(ParseRefusal::Malformed);
                }
                break;
            }
            lines.push(line);
        }
        let mut text = lines.join("\n");
        if !lines.is_empty() {
            text.push('\n');
        }
        if pending.quoted {
            return Ok(Word::literal(text));
        }
        let mut parser = Parser::new(&text, self.depth)?;
        let mut body = parser.unquoted_here_body()?;
        if !parser.pending.is_empty() {
            return Err(ParseRefusal::Malformed);
        }
        parser.fill_word(&mut body)?;
        Ok(body)
    }

    /// Reads a script up to `end`, which is consumed.
    fn script(&mut self, end: End) -> Result<Script, ParseRefusal> {
        let mut pipelines = Vec::new();
        // Whether the last operator still needs a pipeline after it.
        let mut needs = false;
        loop {
            self.skip_blanks();
            match self.peek() {
                None if end == End::Text && !needs => break,
                None => return Err(ParseRefusal::Malformed),
                Some('\n') => {
                    self.newline()?;
                    continue;
                }
                Some(')') if end == End::Paren && !needs => {
                    self.at += 1;
                    break;
                }
                Some(')') => return Err(ParseRefusal::Malformed),
                Some('}') if self.peek_at(1).is_none_or(ends_word) => {
                    if end != End::Brace || needs {
                        return Err(ParseRefusal::Malformed);
                    }
                    self.at += 1;
                    break;
                }
                Some(';' | '&' | '|') => return Err(ParseRefusal::Malformed),
                Some('#') => return Err(ParseRefusal::Comment),
                Some(_) => {}
            }
            pipelines.push(self.pipeline()?);
            needs = false;
            self.skip_blanks();
            match self.peek() {
                Some(';') => {
                    self.at += 1;
                    self.split_check(";&|")?;
                }
                Some('&') if self.peek_at(1) == Some('&') => {
                    self.at += 2;
                    self.split_check(";&|<>(")?;
                    needs = true;
                    self.skip_lines()?;
                }
                Some('&') => {
                    self.at += 1;
                    self.split_check(";&|<>(!")?;
                    // zsh's `&|` and `&!` disown the job; bash reads them otherwise.
                    if matches!(self.peek(), Some('|' | '!')) {
                        return Err(ParseRefusal::Malformed);
                    }
                }
                Some('|') if self.peek_at(1) == Some('|') => {
                    self.at += 2;
                    self.split_check(";&|<>(")?;
                    needs = true;
                    self.skip_lines()?;
                }
                _ => {}
            }
        }
        Ok(Script { pipelines })
    }

    /// Reads a pipeline.
    fn pipeline(&mut self) -> Result<Pipeline, ParseRefusal> {
        let mut commands = vec![self.command()?];
        loop {
            self.skip_blanks();
            if self.peek() != Some('|') || self.peek_at(1) == Some('|') {
                break;
            }
            self.at += 1;
            if self.peek() == Some('&') {
                self.at += 1;
            }
            self.split_check(";&|<>(")?;
            self.skip_lines()?;
            commands.push(self.command()?);
        }
        Ok(Pipeline { commands })
    }

    /// Reads one command of a pipeline.
    fn command(&mut self) -> Result<Command, ParseRefusal> {
        self.skip_blanks();
        match self.peek() {
            Some('(') if self.peek_at(1) == Some('(') => Err(ParseRefusal::Arithmetic),
            Some('(') => {
                self.at += 1;
                self.enter()?;
                let script = self.script(End::Paren)?;
                self.leave()?;
                self.compound_end(script, true)
            }
            Some('{') if self.peek_at(1).is_none_or(ends_word) => {
                if !matches!(self.peek_at(1), Some(' ' | '\t' | '\n')) {
                    return Err(ParseRefusal::Malformed);
                }
                self.at += 1;
                self.enter()?;
                let script = self.script(End::Brace)?;
                self.leave()?;
                self.compound_end(script, false)
            }
            Some('!') => Err(ParseRefusal::Bang),
            Some('#') => Err(ParseRefusal::Comment),
            _ => self.simple(),
        }
    }

    /// The redirections after a subshell's or group's end, which nothing else may follow.
    fn compound_end(&mut self, script: Script, subshell: bool) -> Result<Command, ParseRefusal> {
        if script.pipelines.is_empty() {
            return Err(ParseRefusal::Malformed);
        }
        let mut redirections = Vec::new();
        loop {
            self.skip_blanks();
            match self.peek() {
                None | Some('\n' | ';' | ')' | '|') => break,
                Some('&') if self.peek_at(1) != Some('>') => break,
                Some('<' | '>') if self.peek_at(1) == Some('(') => {
                    return Err(ParseRefusal::Malformed);
                }
                Some('<' | '>' | '&') => redirections.push(self.redirection(None)?),
                Some(c) if c.is_ascii_digit() => match self.descriptor()? {
                    Some(fd) => redirections.push(self.redirection(Some(fd))?),
                    None => return Err(ParseRefusal::Malformed),
                },
                Some('}') if self.peek_at(1).is_none_or(ends_word) => break,
                Some(_) => return Err(ParseRefusal::Malformed),
            }
        }
        Ok(if subshell {
            Command::Subshell {
                script,
                redirections,
            }
        } else {
            Command::Group {
                script,
                redirections,
            }
        })
    }

    /// The descriptor of a redirection that starts here with a number, consumed, or `None` when
    /// the number is a word.
    fn descriptor(&mut self) -> Result<Option<u32>, ParseRefusal> {
        let mut end = self.at;
        while self.chars.get(end).is_some_and(char::is_ascii_digit) {
            end += 1;
        }
        let mut after = end;
        while self.continuation_at(after) {
            after += 2;
        }
        if !matches!(self.chars.get(after), Some('<' | '>')) {
            return Ok(None);
        }
        if after != end {
            return Err(ParseRefusal::SplitOperator);
        }
        if end - self.at != 1 {
            return Err(ParseRefusal::AmbiguousDescriptor);
        }
        let fd = self.chars[self.at].to_digit(10);
        self.at = end;
        Ok(fd)
    }

    /// Whether the text here starts an assignment, `name=` or `name+=`, unquoted.
    fn assignment_name(&self) -> Option<(String, usize)> {
        let mut at = self.at;
        let first = *self.chars.get(at)?;
        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        while self
            .chars
            .get(at)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            at += 1;
        }
        let name: String = self.chars[self.at..at].iter().collect();
        match (self.chars.get(at), self.chars.get(at + 1)) {
            (Some('='), _) => Some((name, at + 1)),
            (Some('+'), Some('=')) => Some((name, at + 2)),
            _ => None,
        }
    }

    /// Reads a simple command.
    fn simple(&mut self) -> Result<Command, ParseRefusal> {
        let mut assignments = Vec::new();
        let mut words: Vec<Word> = Vec::new();
        let mut redirections = Vec::new();
        loop {
            self.skip_blanks();
            let Some(c) = self.peek() else { break };
            match c {
                '\n' | ';' | '|' | ')' => break,
                '&' if self.peek_at(1) != Some('>') => break,
                '(' => return Err(ParseRefusal::Parenthesis),
                '<' | '>' if self.peek_at(1) == Some('(') => {
                    let position = if words.is_empty() {
                        word::Position::Command
                    } else {
                        word::Position::Argument
                    };
                    words.extend(self.word(position)?);
                }
                '<' | '>' | '&' => redirections.push(self.redirection(None)?),
                '{' | '}' if self.peek_at(1).is_none_or(ends_word) => {
                    return Err(ParseRefusal::GroupBrace);
                }
                _ => {
                    if c.is_ascii_digit()
                        && let Some(fd) = self.descriptor()?
                    {
                        redirections.push(self.redirection(Some(fd))?);
                        continue;
                    }
                    if words.is_empty() {
                        if let Some((name, after)) = self.assignment_name() {
                            self.at = after;
                            let value = self
                                .word(word::Position::Assignment)?
                                .unwrap_or_else(Word::empty);
                            assignments.push(Assignment { name, value });
                            continue;
                        }
                        let Some(word) = self.word(word::Position::Command)? else {
                            return Err(ParseRefusal::Malformed);
                        };
                        if let Arg::Literal(text) = word.argv()
                            && !word.is_quoted()
                            && RESERVED.contains(&text.as_str())
                        {
                            return Err(ParseRefusal::ReservedWord);
                        }
                        words.push(word);
                    } else {
                        let Some(word) = self.word(word::Position::Argument)? else {
                            return Err(ParseRefusal::Malformed);
                        };
                        words.push(word);
                    }
                }
            }
        }
        if words.is_empty() && assignments.is_empty() {
            return Err(if redirections.is_empty() {
                ParseRefusal::Malformed
            } else {
                ParseRefusal::NoCommandWord
            });
        }
        Ok(Command::Simple {
            assignments,
            words,
            redirections,
        })
    }

    /// Reads a redirection whose operator starts here, after its descriptor.
    fn redirection(&mut self, fd: Option<u32>) -> Result<Redirection, ParseRefusal> {
        use RedirectOperator as Op;

        if self.is_numeric_glob() {
            return Err(ParseRefusal::NumericGlob);
        }
        let joins = ";&|<>(-!";
        let first = self.next().ok_or(ParseRefusal::Malformed)?;
        self.split_check(joins)?;
        let take = |parser: &mut Parser, c: char| -> Result<bool, ParseRefusal> {
            if parser.peek() == Some(c) {
                parser.at += 1;
                parser.split_check(joins)?;
                return Ok(true);
            }
            Ok(false)
        };
        let operator = match first {
            '&' => {
                if !take(self, '>')? {
                    return Err(ParseRefusal::Malformed);
                }
                if take(self, '>')? {
                    Op::AppendBoth
                } else {
                    Op::Both
                }
            }
            '<' => {
                if take(self, '<')? {
                    if take(self, '<')? {
                        Op::HereString
                    } else if take(self, '-')? {
                        Op::HereDocumentStripped
                    } else {
                        Op::HereDocument
                    }
                } else if take(self, '&')? {
                    Op::DuplicateInput
                } else if take(self, '>')? {
                    Op::ReadWrite
                } else {
                    Op::Input
                }
            }
            _ => {
                if take(self, '>')? {
                    Op::Append
                } else if take(self, '&')? {
                    Op::DuplicateOutput
                } else if take(self, '|')? {
                    Op::Clobber
                } else {
                    Op::Output
                }
            }
        };
        let duplicates = matches!(operator, Op::DuplicateInput | Op::DuplicateOutput);
        if duplicates && self.peek() == Some('-') && self.peek_at(1).is_some_and(|c| !ends_word(c))
        {
            return Err(ParseRefusal::ClosedDescriptor);
        }
        self.skip_blanks();
        // zsh reads `>!` and `>>!` as operators.
        if self.peek() == Some('!') {
            return Err(ParseRefusal::Bang);
        }
        let start = self.at;
        let target = self
            .word(word::Position::Argument)?
            .ok_or(ParseRefusal::Malformed)?;
        let digits = self.chars[start..self.at].iter().all(char::is_ascii_digit);
        if digits && matches!(self.peek(), Some('<' | '>')) {
            return Err(ParseRefusal::AmbiguousDescriptor);
        }
        let mut redirection = Redirection {
            fd,
            operator,
            target,
            here_document: None,
            slot: None,
        };
        if matches!(operator, Op::HereDocument | Op::HereDocumentStripped) {
            let Arg::Literal(delimiter) = redirection.target.argv() else {
                return Err(ParseRefusal::Malformed);
            };
            let slot = self.bodies.len();
            self.bodies.push(None);
            self.pending.push(Pending {
                delimiter,
                strip_tabs: operator == Op::HereDocumentStripped,
                quoted: redirection.target.is_quoted(),
                depth: self.depth,
                slot,
            });
            redirection.slot = Some(slot);
        }
        Ok(redirection)
    }

    /// Whether the `<` here starts one of zsh's numeric globs, such as `<1-5>` or `<->`.
    fn is_numeric_glob(&self) -> bool {
        let digits = |mut at: usize| {
            while self.chars.get(at).is_some_and(char::is_ascii_digit) {
                at += 1;
            }
            at
        };
        let dash = digits(self.at + 1);
        self.peek() == Some('<')
            && self.chars.get(dash) == Some(&'-')
            && self.chars.get(digits(dash + 1)) == Some(&'>')
    }

    /// Moves each here-document body into its redirection.
    fn fill_script(&mut self, script: &mut Script) -> Result<(), ParseRefusal> {
        for pipeline in &mut script.pipelines {
            for command in &mut pipeline.commands {
                let redirections = match command {
                    Command::Simple {
                        assignments,
                        words,
                        redirections,
                    } => {
                        for assignment in assignments {
                            self.fill_word(&mut assignment.value)?;
                        }
                        for word in words {
                            self.fill_word(word)?;
                        }
                        redirections
                    }
                    Command::Subshell {
                        script,
                        redirections,
                    }
                    | Command::Group {
                        script,
                        redirections,
                    } => {
                        self.fill_script(script)?;
                        redirections
                    }
                };
                for redirection in redirections {
                    self.fill_word(&mut redirection.target)?;
                    if let Some(slot) = redirection.slot.take() {
                        let body = self.bodies[slot].take().ok_or(ParseRefusal::Malformed)?;
                        redirection.here_document = Some(body);
                    }
                }
            }
        }
        Ok(())
    }

    /// Fills the here-documents of a word's inner scripts.
    fn fill_word(&mut self, word: &mut Word) -> Result<(), ParseRefusal> {
        for script in word.inner_scripts_mut() {
            self.fill_script(script)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{ParseRefusal, parse};

    #[test]
    fn an_empty_text_is_malformed() {
        for text in ["", "  ", "\n"] {
            assert_eq!(parse(text), Err(ParseRefusal::Malformed), "{text:?}");
        }
    }

    #[test]
    fn a_here_document_needs_its_body() {
        assert_eq!(parse("cat <<EOF"), Err(ParseRefusal::Malformed));
        assert_eq!(parse("cat <<EOF\nx\n"), Err(ParseRefusal::Malformed));
        assert!(parse("cat <<EOF\nx\nEOF").is_ok());
    }
}
