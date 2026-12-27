//! Words: the parts a shell word is read into, and what the word gives in an argv.

use super::{End, ParseRefusal, Parser, Script, ends_word};

/// One part of a word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Text the shells take as it is: unquoted text of the literal set, quoted text, escapes,
    /// and `$'…'` decoded.
    Literal(String),
    /// A value known only when the command runs: a parameter, a substitution, a process
    /// substitution, or an unquoted glob character, brace or other character outside the literal
    /// set.
    RunTime,
    /// The parsed text of a command or process substitution, kept beside its `RunTime` part.
    Inner(Script),
}

/// What a word gives in an argv.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arg {
    /// One word of this text.
    Literal(String),
    /// Any number of words, none included: field splitting, globs and braces can each give
    /// several words or none.
    Any,
}

/// A word, as a list of parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    parts: Vec<Part>,
    /// Whether any of it was quoted or escaped.
    quoted: bool,
}

impl Word {
    /// A word of no part, such as an empty assignment value.
    pub(super) fn empty() -> Word {
        Word {
            parts: Vec::new(),
            quoted: false,
        }
    }

    /// A word of one literal part, a quoted here-document's body.
    pub(super) fn literal(text: String) -> Word {
        Word {
            parts: vec![Part::Literal(text)],
            quoted: true,
        }
    }

    /// The parts, in order.
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// Whether any of the word was quoted or escaped.
    pub fn is_quoted(&self) -> bool {
        self.quoted
    }

    /// The word's text when every part is literal, and [`Arg::Any`] otherwise.
    pub fn argv(&self) -> Arg {
        let mut text = String::new();
        for part in &self.parts {
            match part {
                Part::Literal(literal) => text.push_str(literal),
                Part::RunTime | Part::Inner(_) => return Arg::Any,
            }
        }
        Arg::Literal(text)
    }

    /// The scripts of the word's command and process substitutions.
    pub fn inner_scripts(&self) -> impl Iterator<Item = &Script> {
        self.parts.iter().filter_map(|part| match part {
            Part::Inner(script) => Some(script),
            _ => None,
        })
    }

    pub(super) fn inner_scripts_mut(&mut self) -> impl Iterator<Item = &mut Script> {
        self.parts.iter_mut().filter_map(|part| match part {
            Part::Inner(script) => Some(script),
            _ => None,
        })
    }

    fn push_char(&mut self, c: char) {
        match self.parts.last_mut() {
            Some(Part::Literal(text)) => text.push(c),
            _ => self.parts.push(Part::Literal(c.to_string())),
        }
    }

    /// Opens quoted text, so that empty quotes still give a literal part.
    fn open_quotes(&mut self) {
        self.quoted = true;
        if !matches!(self.parts.last(), Some(Part::Literal(_))) {
            self.parts.push(Part::Literal(String::new()));
        }
    }

    fn run_time(&mut self) {
        if self.parts.last() != Some(&Part::RunTime) {
            self.parts.push(Part::RunTime);
        }
    }

    fn inner(&mut self, script: Script) {
        self.parts.push(Part::RunTime);
        self.parts.push(Part::Inner(script));
    }
}

/// Where a word stands, which decides what it may hold.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Position {
    /// A word that may be the command word.
    Command,
    /// An assignment's value.
    Assignment,
    /// An argument or a redirection target.
    Argument,
}

/// The quoting text is read under.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quoting {
    /// Unquoted text of a word.
    Bare,
    /// Double quotes.
    Double,
    /// The body of a here-document with an unquoted delimiter.
    HereBody,
}

/// Whether an unquoted `c` is literal in a word, where it is not the word's first character.
fn is_literal(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '-' | '_' | '.' | '/' | ':' | '%' | '+' | '@' | ',' | '=')
}

impl Parser {
    /// Reads a word at `position`; `None` when none starts here.
    pub(super) fn word(&mut self, position: Position) -> Result<Option<Word>, ParseRefusal> {
        let start = self.at;
        let mut word = Word::empty();
        while let Some(c) = self.peek() {
            let at_start = self.at == start;
            match c {
                '<' | '>' if at_start && self.peek_at(1) == Some('(') => {
                    self.at += 2;
                    self.substitution(&mut word)?;
                }
                '=' if at_start && self.peek_at(1) == Some('(') => {
                    self.at += 2;
                    self.substitution(&mut word)?;
                }
                _ if ends_word(c) => break,
                '\\' => {
                    self.at += 1;
                    match self.next() {
                        None => return Err(ParseRefusal::Malformed),
                        Some('\n') => {}
                        Some(escaped) => {
                            word.quoted = true;
                            word.push_char(escaped);
                        }
                    }
                }
                '\'' => {
                    self.at += 1;
                    word.open_quotes();
                    loop {
                        match self.next() {
                            None => return Err(ParseRefusal::Malformed),
                            Some('\'') => break,
                            Some(quoted) => word.push_char(quoted),
                        }
                    }
                }
                '"' => {
                    self.at += 1;
                    word.open_quotes();
                    self.quoted_text(Quoting::Double, &mut word)?;
                }
                '$' => {
                    self.at += 1;
                    self.dollar(Quoting::Bare, &mut word)?;
                }
                '`' => {
                    self.at += 1;
                    self.backtick(false, &mut word)?;
                }
                '#' if at_start && position != Position::Assignment => {
                    return Err(ParseRefusal::Comment);
                }
                '[' if position != Position::Argument => return Err(ParseRefusal::Subscript),
                '=' if at_start => {
                    self.at += 1;
                    word.run_time();
                }
                c if is_literal(c) => {
                    self.at += 1;
                    word.push_char(c);
                }
                _ => {
                    self.at += 1;
                    word.run_time();
                }
            }
        }
        let glued = self.at != start
            && matches!(self.peek(), Some('<' | '>'))
            && self.peek_at(1) == Some('(');
        if self.peek() == Some('(') || glued {
            return Err(ParseRefusal::Parenthesis);
        }
        Ok((self.at != start).then_some(word))
    }

    /// Reads the body of a here-document with an unquoted delimiter: the whole text.
    pub(super) fn unquoted_here_body(&mut self) -> Result<Word, ParseRefusal> {
        let mut word = Word::empty();
        self.quoted_text(Quoting::HereBody, &mut word)?;
        Ok(word)
    }

    /// Reads text in double quotes, after the opening quote, or a here-document's whole body.
    fn quoted_text(&mut self, quoting: Quoting, word: &mut Word) -> Result<(), ParseRefusal> {
        let double = quoting == Quoting::Double;
        loop {
            let Some(c) = self.next() else {
                return if double {
                    Err(ParseRefusal::Malformed)
                } else {
                    Ok(())
                };
            };
            match c {
                '"' if double => return Ok(()),
                '\\' => match self.next() {
                    None if double => return Err(ParseRefusal::Malformed),
                    None => word.push_char('\\'),
                    Some('\n') => {}
                    Some(escaped @ ('$' | '`' | '\\')) => word.push_char(escaped),
                    Some('"') if double => word.push_char('"'),
                    Some(other) => {
                        word.push_char('\\');
                        word.push_char(other);
                    }
                },
                '$' => self.dollar(quoting, word)?,
                '`' => self.backtick(double, word)?,
                _ => word.push_char(c),
            }
        }
    }

    /// Reads what follows a `$`.
    fn dollar(&mut self, quoting: Quoting, word: &mut Word) -> Result<(), ParseRefusal> {
        let bare = quoting == Quoting::Bare;
        match self.peek() {
            Some('\'') if bare => {
                self.at += 1;
                self.ansi_c(word)
            }
            Some('"') if quoting == Quoting::Double => {
                word.push_char('$');
                Ok(())
            }
            Some('\'') => {
                word.push_char('$');
                Ok(())
            }
            Some('"') => Err(ParseRefusal::DollarForm),
            Some('(') if self.peek_at(1) == Some('(') => {
                self.at += 2;
                self.arithmetic()?;
                word.run_time();
                Ok(())
            }
            Some('(') => {
                self.at += 1;
                self.substitution(word)
            }
            Some('[') => Err(ParseRefusal::Arithmetic),
            Some('{') => {
                self.at += 1;
                self.brace_parameter()?;
                word.run_time();
                Ok(())
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                while self
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    self.at += 1;
                }
                self.parameter_end(word)
            }
            Some('0'..='9' | '@' | '*' | '#' | '?' | '-' | '$' | '!') => {
                self.at += 1;
                self.parameter_end(word)
            }
            None => {
                word.push_char('$');
                Ok(())
            }
            Some(c) if bare && ends_word(c) => {
                word.push_char('$');
                Ok(())
            }
            Some(' ' | '\t' | '\n') => {
                word.push_char('$');
                Ok(())
            }
            Some(_) => Err(ParseRefusal::DollarForm),
        }
    }

    /// Ends a parameter, which zsh's subscript may not follow.
    fn parameter_end(&mut self, word: &mut Word) -> Result<(), ParseRefusal> {
        if self.peek() == Some('[') {
            return Err(ParseRefusal::DollarForm);
        }
        word.run_time();
        Ok(())
    }

    /// Reads a `${…}` after its `{`: a name, digits or one special parameter.
    fn brace_parameter(&mut self) -> Result<(), ParseRefusal> {
        let start = self.at;
        loop {
            match self.next() {
                None => return Err(ParseRefusal::Malformed),
                Some('}') => break,
                Some(_) => {}
            }
        }
        let body = &self.chars[start..self.at - 1];
        let name = body
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
            && body.iter().all(|c| c.is_ascii_alphanumeric() || *c == '_');
        let digits = !body.is_empty() && body.iter().all(char::is_ascii_digit);
        let special = matches!(body, ['@' | '*' | '#' | '?' | '-' | '$' | '!']);
        if name || digits || special {
            Ok(())
        } else {
            Err(ParseRefusal::BraceParameter)
        }
    }

    /// Reads a `$((…))` after its `((`: digits, spaces and `+ - * / % ( )` only.
    fn arithmetic(&mut self) -> Result<(), ParseRefusal> {
        let mut depth = 0usize;
        loop {
            match self.next() {
                None => return Err(ParseRefusal::Malformed),
                Some('(') => depth += 1,
                Some(')') if depth > 0 => depth -= 1,
                Some(')') if self.next() == Some(')') => return Ok(()),
                Some(c) if c.is_ascii_digit() || matches!(c, ' ' | '+' | '-' | '*' | '/' | '%') => {
                }
                Some(_) => return Err(ParseRefusal::Arithmetic),
            }
        }
    }

    /// Reads a command or process substitution after its `(`, up to its `)`.
    fn substitution(&mut self, word: &mut Word) -> Result<(), ParseRefusal> {
        self.enter()?;
        let script = self.script(End::Paren)?;
        self.leave()?;
        word.inner(script);
        Ok(())
    }

    /// Reads a backtick substitution after its opening backtick. `\\`, `` \` `` and `\$`, and
    /// `\"` within double quotes, are unescaped before the text is parsed.
    fn backtick(&mut self, double: bool, word: &mut Word) -> Result<(), ParseRefusal> {
        let mut text = String::new();
        loop {
            match self.next() {
                None => return Err(ParseRefusal::Malformed),
                Some('`') => break,
                Some('\\') => match self.next().ok_or(ParseRefusal::Malformed)? {
                    escaped @ ('\\' | '`' | '$') => text.push(escaped),
                    '"' if double => text.push('"'),
                    other => {
                        text.push('\\');
                        text.push(other);
                    }
                },
                Some(c) => text.push(c),
            }
        }
        self.enter()?;
        let script = Parser::new(&text, self.depth)?.inner()?;
        self.leave()?;
        word.inner(script);
        Ok(())
    }

    /// Reads a `$'…'` after its quote, decoding every bash escape.
    fn ansi_c(&mut self, word: &mut Word) -> Result<(), ParseRefusal> {
        word.open_quotes();
        loop {
            let c = match self.next().ok_or(ParseRefusal::Malformed)? {
                '\'' => return Ok(()),
                '\\' => self.ansi_c_escape()?,
                c => c,
            };
            if c == '\0' || (c.is_control() && !matches!(c, '\t' | '\n')) {
                return Err(ParseRefusal::AnsiCControl);
            }
            word.push_char(c);
        }
    }

    /// Decodes one escape of a `$'…'`, after its backslash.
    fn ansi_c_escape(&mut self) -> Result<char, ParseRefusal> {
        let escaped = self.next().ok_or(ParseRefusal::Malformed)?;
        let c = match escaped {
            'a' => '\u{7}',
            'b' => '\u{8}',
            'e' | 'E' => '\u{1b}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            '\\' | '\'' | '"' | '?' => escaped,
            'c' => return Err(ParseRefusal::AnsiCControl),
            '0'..='7' => {
                let mut value = escaped.to_digit(8).unwrap_or_default();
                let mut count = 1;
                while count < 3
                    && let Some(digit) = self.peek().and_then(|c| c.to_digit(8))
                {
                    value = value * 8 + digit;
                    count += 1;
                    self.at += 1;
                }
                let c = char::from_u32(value).filter(char::is_ascii);
                let c = c.ok_or(ParseRefusal::AnsiCEscape)?;
                if c == '\0' || (c.is_control() && !matches!(c, '\t' | '\n')) {
                    return Err(ParseRefusal::AnsiCControl);
                }
                // zsh may read a leading zero as the start of a longer escape.
                if escaped == '0' {
                    return Err(ParseRefusal::AnsiCEscape);
                }
                c
            }
            'x' | 'u' | 'U' => {
                let most = match escaped {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let mut value = 0u32;
                let mut count = 0;
                while count < most
                    && let Some(digit) = self.peek().and_then(|c| c.to_digit(16))
                {
                    value = value * 16 + digit;
                    count += 1;
                    self.at += 1;
                }
                let c = (count > 0).then(|| char::from_u32(value)).flatten();
                let c = c.filter(|c| escaped != 'x' || c.is_ascii());
                c.ok_or(ParseRefusal::AnsiCEscape)?
            }
            _ => return Err(ParseRefusal::AnsiCEscape),
        };
        Ok(c)
    }
}
