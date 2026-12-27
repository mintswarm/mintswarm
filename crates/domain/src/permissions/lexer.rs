//! The shell lexer: reads a command as bash and zsh both do, by POSIX Shell Command Language
//! §2.3 and §2.10, into simple commands.
//!
//! Its answer decides what may run without asking, so it never guesses: a form that runs
//! something the words do not show, that the two shells read differently, or that does not parse
//! is [`Unclassified`]. It assumes the shells' default options, and no alias or function that
//! replaces a command name.

use crate::names::named_enum;

/// The reserved words of bash and zsh in command position, zsh's reserved builtins included.
/// The others, `!`, `{`, `}`, `[[` and `]]`, are refused wherever they stand.
pub(super) const RESERVED: [&str; 28] = [
    "case",
    "coproc",
    "declare",
    "do",
    "done",
    "elif",
    "else",
    "end",
    "esac",
    "export",
    "fi",
    "float",
    "for",
    "foreach",
    "function",
    "if",
    "in",
    "integer",
    "local",
    "nocorrect",
    "readonly",
    "repeat",
    "select",
    "then",
    "time",
    "typeset",
    "until",
    "while",
];

/// The commands that run their arguments as a command, quoted or not, in any letter case.
const WRAPPERS: [&str; 14] = [
    "-", "builtin", "command", "doas", "env", "eval", "exec", "nice", "noglob", "nohup", "sudo",
    "time", "timeout", "xargs",
];

/// The shells, which are wrappers with an option that holds `c`, in any letter case.
const SHELLS: [&str; 4] = ["bash", "dash", "sh", "zsh"];

named_enum! {
    /// Why a command is not read as simple commands. No matcher matches such a command.
    pub enum Unclassified {
        /// The text does not parse: an unfinished quote, a lone final backslash, an operator
        /// without its command, a redirection without its target, or no command at all.
        Malformed => "malformed command",
        /// A control character other than a tab or a newline, quoted or not.
        ControlCharacter => "control character",
        /// A `$` or a backtick that single quotes or a backslash do not make literal.
        Expansion => "expansion",
        /// `<<` in any form.
        HereDocument => "here-document",
        /// `<(` or `>(`.
        ProcessSubstitution => "process substitution",
        /// `&>`, `&>>` or `|&`.
        CombinedRedirection => "combined redirection",
        /// An unquoted `(` or `)`.
        Parenthesis => "parenthesis",
        /// An unquoted `{` or `}`, brace expansion included.
        Brace => "brace",
        /// The unquoted word `[[` or `]]`.
        DoubleBracket => "double bracket",
        /// An unquoted `!`.
        Bang => "exclamation mark",
        /// An unquoted `~` where a shell may expand it.
        Tilde => "tilde expansion",
        /// An unquoted `#` at a word's start.
        Comment => "comment",
        /// An unquoted `=` at a word's start, which zsh expands, `=(` included.
        EqualsExpansion => "equals expansion",
        /// `<` with digits, `-`, digits and `>`, zsh's numeric glob.
        NumericGlob => "numeric glob",
        /// A number before a redirection that bash and zsh do not both read as its descriptor.
        AmbiguousDescriptor => "ambiguous descriptor",
        /// Text glued to the `-` of `>&-` or `<&-`: bash reads another word, zsh a file name.
        ClosedDescriptor => "text after a closed descriptor",
        /// A continuation inside an operator, or between a digit and the redirection after it.
        SplitOperator => "split operator",
        /// Redirections with no command word.
        NoCommandWord => "no command word",
        /// An unquoted reserved word in command position.
        ReservedWord => "reserved word",
        /// An unquoted `=` in the first word.
        Assignment => "assignment",
        /// An unquoted `[` in the first word, which bash may read as a subscript.
        Subscript => "subscript",
        /// A first word that holds a `/`.
        PathCommand => "command given by path",
        /// A first word that runs its arguments as a command.
        Wrapper => "wrapper command",
        /// A shell with an option that holds `c`.
        NestedShell => "nested shell command",
    }
}

impl std::error::Error for Unclassified {}

/// A command's simple commands, in order: at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellCommands(Vec<SimpleCommand>);

impl ShellCommands {
    /// The commands as read elsewhere; `None` when there is none.
    pub fn new(commands: Vec<SimpleCommand>) -> Option<ShellCommands> {
        (!commands.is_empty()).then_some(ShellCommands(commands))
    }

    /// The simple commands, never empty.
    pub fn as_slice(&self) -> &[SimpleCommand] {
        &self.0
    }
}

/// One simple command: at least one word, with its redirections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimpleCommand {
    words: Vec<Word>,
    redirections: Vec<Redirection>,
}

impl SimpleCommand {
    /// The command as read elsewhere; `None` when it has no word.
    pub fn new(words: Vec<Word>, redirections: Vec<Redirection>) -> Option<SimpleCommand> {
        (!words.is_empty()).then_some(SimpleCommand {
            words,
            redirections,
        })
    }

    /// The argv, never empty. Redirections and their targets are not part of it.
    pub fn words(&self) -> &[Word] {
        &self.words
    }

    /// The redirections, in order.
    pub fn redirections(&self) -> &[Redirection] {
        &self.redirections
    }

    /// Whether a word of the argv holds an unquoted glob character. Redirection targets do not
    /// count.
    pub fn has_unquoted_glob(&self) -> bool {
        self.words.iter().any(Word::has_unquoted_glob)
    }
}

/// A word after quote removal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    text: String,
    unquoted_glob: bool,
}

impl Word {
    /// A word with its text after quote removal, and whether it holds an unquoted `*`, `?` or
    /// `[`.
    pub fn new(text: impl Into<String>, unquoted_glob: bool) -> Word {
        Word {
            text: text.into(),
            unquoted_glob,
        }
    }

    /// The text after quote removal.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the word holds an unquoted `*`, `?` or `[`, so that the shell may replace it.
    pub fn has_unquoted_glob(&self) -> bool {
        self.unquoted_glob
    }
}

/// A redirection of a simple command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirection {
    /// The file descriptor written before the operator.
    pub fd: Option<u32>,
    /// The operator.
    pub operator: RedirectionOperator,
    /// The target after quote removal: a file name, or a descriptor or `-` after `<&` and `>&`.
    pub target: String,
}

named_enum! {
    /// A redirection operator.
    pub enum RedirectionOperator {
        /// Reads from the target.
        Input => "<",
        /// Writes to the target.
        Output => ">",
        /// Appends to the target.
        Append => ">>",
        /// Duplicates or closes an input descriptor.
        DuplicateInput => "<&",
        /// Duplicates or closes an output descriptor, or writes both outputs to a file.
        DuplicateOutput => ">&",
        /// Opens the target for reading and writing.
        ReadWrite => "<>",
        /// Writes to the target even when it exists.
        Clobber => ">|",
    }
}

/// A character of the text with its quoting taken away.
#[derive(Clone, Copy, Debug)]
pub(super) struct Symbol {
    /// What stands here.
    pub kind: SymbolKind,
    /// Whether a continuation stands right before it.
    continued: bool,
}

/// What a [`Symbol`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SymbolKind {
    /// An unquoted character.
    Plain(char),
    /// A quoted character.
    Quoted(char),
    /// An opening quote, so that empty quotes still make a word.
    Quotes,
}

use SymbolKind::{Plain, Quoted, Quotes};

/// The text with its quoting read.
pub(super) struct Scan {
    /// The characters, continuations dropped.
    pub symbols: Vec<Symbol>,
    /// Whether a continuation was dropped anywhere.
    pub continuations: bool,
}

/// Reads the quoting of `text`: single quotes, double quotes and backslashes, with the
/// continuations outside single quotes dropped. The lexer and the matcher reader share it.
pub(super) fn scan(text: &str) -> Result<Scan, Unclassified> {
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
    {
        return Err(Unclassified::ControlCharacter);
    }
    let mut scan = Scan {
        symbols: Vec::new(),
        continuations: false,
    };
    let mut continued = false;
    let mut push = |kind, continued: &mut bool| {
        scan.symbols.push(Symbol {
            kind,
            continued: std::mem::take(continued),
        });
    };
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next().ok_or(Unclassified::Malformed)? {
                '\n' => {
                    continued = true;
                    scan.continuations = true;
                }
                escaped => push(Quoted(escaped), &mut continued),
            },
            '\'' => {
                push(Quotes, &mut continued);
                loop {
                    match chars.next().ok_or(Unclassified::Malformed)? {
                        '\'' => break,
                        literal => push(Quoted(literal), &mut continued),
                    }
                }
            }
            '"' => {
                push(Quotes, &mut continued);
                loop {
                    match chars.next().ok_or(Unclassified::Malformed)? {
                        '"' => break,
                        '$' | '`' => return Err(Unclassified::Expansion),
                        '\\' => match chars.next().ok_or(Unclassified::Malformed)? {
                            '\n' => scan.continuations = true,
                            escaped @ ('$' | '`' | '"' | '\\') => {
                                push(Quoted(escaped), &mut continued);
                            }
                            other => {
                                push(Quoted('\\'), &mut continued);
                                push(Quoted(other), &mut continued);
                            }
                        },
                        literal => push(Quoted(literal), &mut continued),
                    }
                }
            }
            '$' | '`' => return Err(Unclassified::Expansion),
            plain => push(Plain(plain), &mut continued),
        }
    }
    Ok(scan)
}

/// Reads `text` as simple commands.
///
/// # Errors
///
/// Why the text is not read as simple commands, whenever that is in doubt. When several reasons
/// hold, any one of them is given.
pub fn lex(text: &str) -> Result<ShellCommands, Unclassified> {
    let symbols = scan(text)?.symbols;
    let mut reader = Reader {
        symbols: &symbols,
        commands: Vec::new(),
        first: None,
        words: Vec::new(),
        redirections: Vec::new(),
        incomplete: false,
    };
    let mut at = 0;
    while let Some(symbol) = symbols.get(at) {
        at = match symbol.kind {
            Plain(' ' | '\t') => at + 1,
            Plain('\n') => {
                if reader.in_command() {
                    reader.finish_command()?;
                }
                at + 1
            }
            Plain(';' | '&' | '|') => reader.separator(at)?,
            Plain('<' | '>') => reader.redirection(at, None)?,
            Plain('(' | ')') => return Err(Unclassified::Parenthesis),
            _ => reader.word(at)?,
        };
    }
    if reader.in_command() {
        reader.finish_command()?;
    }
    if reader.incomplete {
        return Err(Unclassified::Malformed);
    }
    ShellCommands::new(reader.commands).ok_or(Unclassified::Malformed)
}

/// The lexer's state between two tokens. Its methods take the index a token starts at and give
/// the index after it.
struct Reader<'a> {
    symbols: &'a [Symbol],
    commands: Vec<SimpleCommand>,
    /// The first word of the command being read, as written.
    first: Option<&'a [Symbol]>,
    words: Vec<Word>,
    redirections: Vec<Redirection>,
    /// Whether the last operator still needs a command after it.
    incomplete: bool,
}

impl<'a> Reader<'a> {
    fn in_command(&self) -> bool {
        !(self.words.is_empty() && self.redirections.is_empty())
    }

    /// The unquoted character at `at`.
    fn plain(&self, at: usize) -> Option<char> {
        match self.symbols.get(at)?.kind {
            Plain(c) => Some(c),
            Quoted(_) | Quotes => None,
        }
    }

    /// The operator character right after the one at `at`. One behind a continuation is refused:
    /// bash joins the two and zsh does not.
    fn next_operator(&self, at: usize) -> Result<Option<char>, Unclassified> {
        let next = self
            .plain(at + 1)
            .filter(|c| matches!(c, ';' | '&' | '|' | '<' | '>' | '('));
        if next.is_some() && self.symbols[at + 1].continued {
            return Err(Unclassified::SplitOperator);
        }
        Ok(next)
    }

    /// The symbols of the word that starts at `at`; empty when none does.
    fn word_symbols(&self, at: usize) -> &'a [Symbol] {
        let rest = self.symbols.get(at..).unwrap_or_default();
        let end = rest.iter().position(|symbol| {
            matches!(
                symbol.kind,
                Plain(' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')')
            )
        });
        &rest[..end.unwrap_or(rest.len())]
    }

    /// Whether `word`, which ends at `end`, is a number a redirection operator follows.
    fn is_descriptor(&self, word: &[Symbol], end: usize) -> bool {
        matches!(self.plain(end), Some('<' | '>'))
            && word
                .iter()
                .all(|symbol| matches!(symbol.kind, Plain('0'..='9')))
    }

    /// Reads a word of the argv, or the descriptor of a redirection with the redirection.
    fn word(&mut self, at: usize) -> Result<usize, Unclassified> {
        let symbols = self.word_symbols(at);
        let end = at + symbols.len();
        if self.is_descriptor(symbols, end) {
            return match symbols {
                [_] if self.symbols[end].continued => Err(Unclassified::SplitOperator),
                [
                    Symbol {
                        kind: Plain(digit), ..
                    },
                ] => self.redirection(end, digit.to_digit(10)),
                _ => Err(Unclassified::AmbiguousDescriptor),
            };
        }
        self.words.push(read_word(symbols)?);
        self.first.get_or_insert(symbols);
        Ok(end)
    }

    /// Reads the redirection whose operator starts at `at`.
    fn redirection(&mut self, at: usize, fd: Option<u32>) -> Result<usize, Unclassified> {
        use RedirectionOperator as Operator;

        if self.is_numeric_glob(at) {
            return Err(Unclassified::NumericGlob);
        }
        let operator = match (self.plain(at), self.next_operator(at)?) {
            (_, Some('(')) => return Err(Unclassified::ProcessSubstitution),
            (Some('<'), Some('<')) => return Err(Unclassified::HereDocument),
            (Some('<'), Some('&')) => Operator::DuplicateInput,
            (Some('<'), Some('>')) => Operator::ReadWrite,
            (Some('<'), _) => Operator::Input,
            (_, Some('>')) => Operator::Append,
            (_, Some('&')) => Operator::DuplicateOutput,
            (_, Some('|')) => Operator::Clobber,
            _ => Operator::Output,
        };
        let duplicates = matches!(
            operator,
            Operator::DuplicateInput | Operator::DuplicateOutput
        );
        let mut start = at + operator.as_str().len();
        while matches!(self.plain(start), Some(' ' | '\t')) {
            start += 1;
        }
        let symbols = self.word_symbols(start);
        let end = start + symbols.len();
        if symbols.is_empty() {
            return Err(Unclassified::Malformed);
        }
        if self.is_descriptor(symbols, end) {
            return Err(match symbols {
                // With a continuation after the 2 in `> 2>f`, only bash reads it as below.
                [_] if self.symbols[end].continued => Unclassified::SplitOperator,
                // Both shells read the 2 in `> 2>f` as the second operator's descriptor, which
                // leaves the first without a target.
                [_] if !duplicates => Unclassified::Malformed,
                // In `2>&1>f` only zsh reads the number so, and in `> 10>f` only bash.
                _ => Unclassified::AmbiguousDescriptor,
            });
        }
        if duplicates && symbols.len() > 1 && symbols[0].kind == Plain('-') {
            return Err(Unclassified::ClosedDescriptor);
        }
        self.redirections.push(Redirection {
            fd,
            operator,
            target: read_word(symbols)?.text,
        });
        Ok(end)
    }

    /// Whether the `<` at `at` starts one of zsh's numeric globs, such as `<1-5>` or `<->`.
    fn is_numeric_glob(&self, at: usize) -> bool {
        let digits = |mut at| {
            while matches!(self.plain(at), Some('0'..='9')) {
                at += 1;
            }
            at
        };
        let dash = digits(at + 1);
        self.plain(at) == Some('<')
            && self.plain(dash) == Some('-')
            && self.plain(digits(dash + 1)) == Some('>')
    }

    /// Reads the `;`, `&`, `&&`, `|` or `||` that starts at `at` and ends a command.
    fn separator(&mut self, at: usize) -> Result<usize, Unclassified> {
        let (length, incomplete) = match (self.plain(at), self.next_operator(at)?) {
            (Some('&'), Some('>')) | (Some('|'), Some('&')) => {
                return Err(Unclassified::CombinedRedirection);
            }
            (Some('&'), Some('&')) | (Some('|'), Some('|')) => (2, true),
            (Some('|'), _) => (1, true),
            _ => (1, false),
        };
        if !self.in_command() {
            return Err(Unclassified::Malformed);
        }
        self.finish_command()?;
        self.incomplete = incomplete;
        Ok(at + length)
    }

    /// Ends the command being read, with the checks of its first word.
    fn finish_command(&mut self) -> Result<(), Unclassified> {
        let first = self.first.take().ok_or(Unclassified::NoCommandWord)?;
        let words = std::mem::take(&mut self.words);
        check_command(first, &words)?;
        let command = SimpleCommand::new(words, std::mem::take(&mut self.redirections));
        self.commands.extend(command);
        self.incomplete = false;
        Ok(())
    }
}

/// Reads a word of a command or a redirection target, quotes removed.
fn read_word(symbols: &[Symbol]) -> Result<Word, Unclassified> {
    let mut word = Word::new("", false);
    let mut previous = None;
    for symbol in symbols {
        match symbol.kind {
            Quotes => {}
            Quoted(c) => {
                word.text.push(c);
                previous = None;
            }
            Plain(c) => {
                // A word is still at its start after empty quotes: zsh expands `""~`.
                let at_start = word.text.is_empty();
                match c {
                    '{' | '}' => return Err(Unclassified::Brace),
                    '!' => return Err(Unclassified::Bang),
                    '#' if at_start => return Err(Unclassified::Comment),
                    '=' if at_start => return Err(Unclassified::EqualsExpansion),
                    // Bash expands the tilde of an argument such as `x=~/q` too.
                    '~' if at_start || matches!(previous, Some('=' | ':')) => {
                        return Err(Unclassified::Tilde);
                    }
                    '*' | '?' | '[' => word.unquoted_glob = true,
                    _ => {}
                }
                word.text.push(c);
                previous = Some(c);
            }
        }
    }
    if is_unquoted(symbols) && matches!(word.text.as_str(), "[[" | "]]") {
        return Err(Unclassified::DoubleBracket);
    }
    Ok(word)
}

/// Whether no part of a word is quoted.
fn is_unquoted(symbols: &[Symbol]) -> bool {
    symbols.iter().all(|symbol| matches!(symbol.kind, Plain(_)))
}

/// Whether `name` finds one of the programs `known` on a file system that ignores letter case, as
/// macOS's does by default. Such a file system also folds the long s and the Kelvin sign, the only
/// characters beyond ASCII that fold to a single ASCII letter.
fn names_one_of(known: &[&str], name: &str) -> bool {
    let folded: String = name
        .chars()
        .map(|c| match c {
            '\u{17f}' => 's',
            '\u{212a}' => 'k',
            c => c.to_ascii_lowercase(),
        })
        .collect();
    known.contains(&folded.as_str())
}

/// Refuses a command whose first word, written as `first`, is more than a command name.
fn check_command(first: &[Symbol], words: &[Word]) -> Result<(), Unclassified> {
    let Some((name, arguments)) = words.split_first() else {
        return Err(Unclassified::NoCommandWord);
    };
    let name = name.text.as_str();
    let unquoted = is_unquoted(first);
    let holds = |c| first.iter().any(|symbol| symbol.kind == Plain(c));
    // Reserved words are the shell's own, not files, so their letter case counts.
    if unquoted && RESERVED.contains(&name) {
        return Err(Unclassified::ReservedWord);
    }
    if holds('=') {
        return Err(Unclassified::Assignment);
    }
    // Bash reads `a[1 ]=2` as one assignment, blank and all.
    if holds('[') && !(unquoted && name == "[") {
        return Err(Unclassified::Subscript);
    }
    if name.contains('/') {
        return Err(Unclassified::PathCommand);
    }
    if names_one_of(&WRAPPERS, name) {
        return Err(Unclassified::Wrapper);
    }
    let runs_text = |word: &Word| {
        let option = word.text.as_str();
        option.starts_with(['-', '+']) && !option.starts_with("--") && option.contains('c')
    };
    if names_one_of(&SHELLS, name) && arguments.iter().any(runs_text) {
        return Err(Unclassified::NestedShell);
    }
    Ok(())
}
