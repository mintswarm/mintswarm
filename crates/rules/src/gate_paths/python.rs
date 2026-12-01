//! The Python load sites: a small lexer that skips comments and reads strings as tokens, and the
//! anchored `Path` chains, module constants, `spec_from_file_location` calls and subprocess argv
//! entries read from its tokens; and the lines of a script that climb, for a script a crate test
//! runs.

use std::collections::HashMap;

use super::{Found, extend, from_dirs, segments};

/// The subprocess functions whose first argument is an argv list.
const SUBPROCESS: [&str; 5] = ["run", "call", "check_call", "check_output", "Popen"];

/// The operators of more than one character, longest first.
const OPERATORS: [&str; 23] = [
    "**=", "//=", ">>=", "<<=", "...", "**", "//", ">>", "<<", "<=", ">=", "==", "!=", "->", ":=",
    "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
];

/// One token.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    /// A name.
    Name(String),
    /// A number.
    Num(String),
    /// A string literal's value, or `None` for an f-string.
    Str(Option<String>),
    /// An operator or a bracket.
    Op(String),
    /// The end of a logical line.
    Newline,
}

/// A token with where it starts.
#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    /// The line, from 1.
    line: usize,
    /// Whether it starts a logical line at column 0.
    first: bool,
}

/// The loads `text`, the Python script at `script`, names, with `dirs` the gate's working
/// directories.
pub(super) fn scan(script: &str, text: &str, dirs: &[String]) -> Vec<Found> {
    let tokens = lex(text);
    let mut scanner = Scanner {
        tokens: &tokens,
        script: segments(script),
        constants: HashMap::new(),
    };
    scanner.constants();
    scanner.loads(dirs)
}

/// The lines of the Python script `text` that climb: `parents` followed by `[`, or a literal with
/// a `..` part that is an operand of `/` or an argument of `Path(`, `open(` or `os.path.join(`.
pub(super) fn escapes(text: &str) -> Vec<usize> {
    let tokens = lex(text);
    let op = |index: Option<usize>, op: &str| matches!(index.and_then(|index| tokens.get(index)), Some(Token { tok: Tok::Op(o), .. }) if o == op);
    let name = |index: usize, name: &str| matches!(tokens.get(index), Some(Token { tok: Tok::Name(n), .. }) if n == name);
    // The callee of the call whose argument list holds `index`.
    let callee = |index: usize| {
        let mut depth = 0usize;
        for at in (0..index).rev() {
            match &tokens[at].tok {
                Tok::Op(o) if matches!(o.as_str(), ")" | "]" | "}") => depth += 1,
                Tok::Op(o) if matches!(o.as_str(), "[" | "{") => depth = depth.checked_sub(1)?,
                Tok::Op(o) if o == "(" => match depth.checked_sub(1) {
                    Some(up) => depth = up,
                    None => return at.checked_sub(1),
                },
                Tok::Newline => return None,
                _ => {}
            }
        }
        None
    };
    let mut lines = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let parents = name(index, "parents") && op(Some(index + 1), "[");
        let climbs = matches!(&token.tok, Tok::Str(Some(value)) if value.split('/').any(|part| part == ".."))
            && (op(index.checked_sub(1), "/")
                || op(Some(index + 1), "/")
                || callee(index).is_some_and(|at| {
                    name(at, "Path")
                        || name(at, "open")
                        || (name(at, "join")
                            && op(at.checked_sub(1), ".")
                            && at >= 2
                            && name(at - 2, "path"))
                }));
        if (parents || climbs) && lines.last() != Some(&token.line) {
            lines.push(token.line);
        }
    }
    lines
}

/// The tokens of `text`.
fn lex(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let mut line_start = 0;
    let mut depth: usize = 0;
    let mut open = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            if depth == 0 && open {
                tokens.push(Token {
                    tok: Tok::Newline,
                    line,
                    first: false,
                });
                open = false;
            }
            i += 1;
            line += 1;
            line_start = i;
            continue;
        }
        if c == '\\' && matches!(chars.get(i + 1), Some('\n')) {
            i += 2;
            line += 1;
            line_start = i;
            continue;
        }
        if c == '\\' && chars.get(i + 1) == Some(&'\r') && chars.get(i + 2) == Some(&'\n') {
            i += 3;
            line += 1;
            line_start = i;
            continue;
        }
        if matches!(c, ' ' | '\t' | '\r' | '\x0c') {
            i += 1;
            continue;
        }
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let start_line = line;
        let first = !open && depth == 0 && i == line_start;
        let tok = if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            match (prefix(&word), chars.get(i)) {
                (Some((raw, format)), Some('"' | '\'')) => {
                    string(&chars, &mut i, &mut line, &mut line_start, raw, format)
                }
                _ => Tok::Name(word),
            }
        } else if c.is_ascii_digit()
            || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '.')) {
                i += 1;
            }
            Tok::Num(chars[start..i].iter().collect())
        } else if c == '"' || c == '\'' {
            string(&chars, &mut i, &mut line, &mut line_start, false, false)
        } else {
            let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
            let op = OPERATORS
                .iter()
                .find(|op| rest.starts_with(**op))
                .map_or_else(|| c.to_string(), |op| (*op).to_owned());
            i += op.chars().count();
            match op.as_str() {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            Tok::Op(op)
        };
        tokens.push(Token {
            tok,
            line: start_line,
            first,
        });
        open = true;
    }
    tokens
}

/// Whether `word` is a string prefix, and then whether it is raw and whether it is an f-string.
fn prefix(word: &str) -> Option<(bool, bool)> {
    let lower = word.to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 2 || !lower.chars().all(|c| "rbuf".contains(c)) {
        return None;
    }
    let mut seen = lower.chars().collect::<Vec<_>>();
    seen.sort_unstable();
    seen.dedup();
    if seen.len() != lower.len() || (lower.contains('u') && lower.len() > 1) {
        return None;
    }
    if lower.contains('b') && lower.contains('f') {
        return None;
    }
    Some((lower.contains('r'), lower.contains('f')))
}

/// The string literal opening at `chars[*i]`, read to its end; `None` for an f-string. An
/// unterminated single-quoted string ends at its line.
fn string(
    chars: &[char],
    i: &mut usize,
    line: &mut usize,
    line_start: &mut usize,
    raw: bool,
    format: bool,
) -> Tok {
    let quote = chars[*i];
    let triple = chars.get(*i + 1) == Some(&quote) && chars.get(*i + 2) == Some(&quote);
    *i += if triple { 3 } else { 1 };
    let mut value = String::new();
    let newline = |i: usize, line: &mut usize, line_start: &mut usize| {
        *line += 1;
        *line_start = i + 1;
    };
    while *i < chars.len() {
        let c = chars[*i];
        if c == quote {
            if !triple {
                *i += 1;
                break;
            }
            if chars.get(*i + 1) == Some(&quote) && chars.get(*i + 2) == Some(&quote) {
                *i += 3;
                break;
            }
        }
        if c == '\n' {
            if !triple {
                break;
            }
            newline(*i, line, line_start);
        }
        if c == '\\' && *i + 1 < chars.len() {
            let next = chars[*i + 1];
            if next == '\n' {
                newline(*i + 1, line, line_start);
            }
            if raw {
                value.push(c);
                value.push(next);
            } else {
                match next {
                    '\n' => {}
                    'n' => value.push('\n'),
                    't' => value.push('\t'),
                    '\\' | '\'' | '"' => value.push(next),
                    other => {
                        value.push('\\');
                        value.push(other);
                    }
                }
            }
            *i += 2;
            continue;
        }
        value.push(c);
        *i += 1;
    }
    Tok::Str((!format).then_some(value))
}

/// A parsed `Path` chain.
struct Chain {
    /// The index just after it.
    end: usize,
    /// Its path, or `None` when it climbs above the root.
    path: Option<Vec<String>>,
    /// Whether its last step joins a literal.
    literal: bool,
}

/// The tokens of one script and the module constants found in them.
struct Scanner<'t> {
    tokens: &'t [Token],
    /// The script's own path.
    script: Vec<String>,
    /// The module constants with their paths.
    constants: HashMap<String, Vec<String>>,
}

impl Scanner<'_> {
    fn tok(&self, index: usize) -> Option<&Tok> {
        self.tokens.get(index).map(|token| &token.tok)
    }

    fn is_op(&self, index: usize, op: &str) -> bool {
        matches!(self.tok(index), Some(Tok::Op(o)) if o == op)
    }

    fn is_name(&self, index: usize, name: &str) -> bool {
        matches!(self.tok(index), Some(Tok::Name(n)) if n == name)
    }

    fn literal(&self, index: usize) -> Option<&str> {
        match self.tok(index) {
            Some(Tok::Str(Some(value))) => Some(value),
            _ => None,
        }
    }

    /// The anchor at `index`, `Path(__file__)`, `pathlib.Path(__file__)` or a known constant, not
    /// preceded by `.`: the index after it and its path.
    fn anchor(&self, index: usize) -> Option<(usize, Vec<String>)> {
        if index > 0 && self.is_op(index - 1, ".") {
            return None;
        }
        let file = |at: usize| {
            self.is_op(at, "(") && self.is_name(at + 1, "__file__") && self.is_op(at + 2, ")")
        };
        if self.is_name(index, "pathlib")
            && self.is_op(index + 1, ".")
            && self.is_name(index + 2, "Path")
            && file(index + 3)
        {
            return Some((index + 6, self.script.clone()));
        }
        if self.is_name(index, "Path") && file(index + 1) {
            return Some((index + 4, self.script.clone()));
        }
        match self.tok(index) {
            Some(Tok::Name(name)) => self
                .constants
                .get(name)
                .map(|path| (index + 1, path.clone())),
            _ => None,
        }
    }

    /// The chain starting at `index`, if an anchor starts there.
    fn chain(&self, index: usize) -> Option<Chain> {
        let (mut at, path) = self.anchor(index)?;
        let mut path = Some(path);
        let mut literal = false;
        loop {
            if self.is_op(at, ".") {
                let name = match self.tok(at + 1) {
                    Some(Tok::Name(name)) => name.as_str(),
                    _ => break,
                };
                match name {
                    "resolve" | "absolute"
                        if self.is_op(at + 2, "(") && self.is_op(at + 3, ")") =>
                    {
                        at += 4;
                    }
                    "parent" => {
                        path = path.and_then(|mut path| path.pop().map(|_| path));
                        literal = false;
                        at += 2;
                    }
                    "parents" if self.is_op(at + 2, "[") && self.is_op(at + 4, "]") => {
                        let Some(Tok::Num(n)) = self.tok(at + 3) else {
                            break;
                        };
                        let Ok(n) = n.parse::<usize>() else {
                            break;
                        };
                        path = path.and_then(|mut path| {
                            (path.len() > n).then(|| {
                                path.truncate(path.len() - n - 1);
                                path
                            })
                        });
                        literal = false;
                        at += 5;
                    }
                    "with_name" if self.is_op(at + 2, "(") && self.is_op(at + 4, ")") => {
                        let Some(name) = self.literal(at + 3) else {
                            break;
                        };
                        path = path.and_then(|mut path| {
                            path.pop()?;
                            extend(path, name)
                        });
                        literal = true;
                        at += 5;
                    }
                    _ => break,
                }
            } else if self.is_op(at, "/") {
                let Some(lit) = self.literal(at + 1) else {
                    break;
                };
                path = path.and_then(|path| extend(path, lit));
                literal = true;
                at += 2;
            } else {
                break;
            }
        }
        Some(Chain {
            end: at,
            path,
            literal,
        })
    }

    /// Records each logical line at column 0 of the form `NAME = chain`, in order.
    fn constants(&mut self) {
        for index in 0..self.tokens.len() {
            let Some(Tok::Name(name)) = self.tok(index) else {
                continue;
            };
            if !self.tokens[index].first || !self.is_op(index + 1, "=") {
                continue;
            }
            let Some(chain) = self.chain(index + 2) else {
                continue;
            };
            let whole = matches!(self.tok(chain.end), None | Some(Tok::Newline));
            if let (true, Some(path)) = (whole, chain.path) {
                self.constants.insert(name.clone(), path);
            }
        }
    }

    /// The ranges of the comma-separated items in the bracket opened at `open`.
    fn items(&self, open: usize) -> Vec<(usize, usize)> {
        let mut items = Vec::new();
        let mut depth = 0;
        let mut start = open + 1;
        for index in open + 1..self.tokens.len() {
            match self.tok(index) {
                Some(Tok::Op(op)) if matches!(op.as_str(), "(" | "[" | "{") => depth += 1,
                Some(Tok::Op(op)) if matches!(op.as_str(), ")" | "]" | "}") => {
                    if depth == 0 {
                        if start < index {
                            items.push((start, index));
                        }
                        return items;
                    }
                    depth -= 1;
                }
                Some(Tok::Op(op)) if op == "," && depth == 0 => {
                    items.push((start, index));
                    start = index + 1;
                }
                Some(Tok::Newline) => return items,
                _ => {}
            }
        }
        items
    }

    /// The path a bare known constant or a whole chain over `start..end` names.
    fn path_of(&self, start: usize, end: usize) -> Option<Vec<String>> {
        let chain = self.chain(start)?;
        if chain.end == end { chain.path } else { None }
    }

    /// The candidates of the argv entry or argument over `start..end`.
    fn argument(&self, start: usize, end: usize, dirs: &[String], argv: bool) -> Vec<String> {
        if end == start + 1
            && let Some(lit) = self.literal(start)
        {
            return from_dirs(dirs, lit);
        }
        let path = if argv
            && self.is_name(start, "str")
            && self.is_op(start + 1, "(")
            && end > start + 3
            && self.is_op(end - 1, ")")
        {
            self.path_of(start + 2, end - 1)
        } else if argv || end == start + 1 {
            self.path_of(start, end)
        } else {
            None
        };
        path.map(|path| vec![path.join("/")]).unwrap_or_default()
    }

    /// The loads of the script: chain loads, `spec_from_file_location` and subprocess argv.
    fn loads(&self, dirs: &[String]) -> Vec<Found> {
        let mut out = Vec::new();
        let mut file = |line: usize, candidates: Vec<String>, dirs: bool| {
            if !candidates.is_empty() {
                out.push(Found {
                    line,
                    candidates,
                    dirs,
                });
            }
        };
        let mut index = 0;
        while index < self.tokens.len() {
            let line = self.tokens[index].line;
            if let Some(chain) = self.chain(index) {
                if let (true, Some(path)) = (chain.literal, chain.path) {
                    file(line, vec![path.join("/")], true);
                }
                index = chain.end.max(index + 1);
                continue;
            }
            if self.is_name(index, "spec_from_file_location") && self.is_op(index + 1, "(") {
                if let Some(&(start, end)) = self.items(index + 1).get(1) {
                    file(line, self.argument(start, end, dirs, false), false);
                }
            } else if self.is_name(index, "subprocess")
                && !(index > 0 && self.is_op(index - 1, "."))
                && self.is_op(index + 1, ".")
                && matches!(self.tok(index + 2), Some(Tok::Name(name)) if SUBPROCESS.contains(&name.as_str()))
                && self.is_op(index + 3, "(")
                && self.is_op(index + 4, "[")
            {
                for (start, end) in self.items(index + 4) {
                    let line = self.tokens[start].line;
                    file(line, self.argument(start, end, dirs, true), false);
                }
            }
            index += 1;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<Tok> {
        lex(text).into_iter().map(|token| token.tok).collect()
    }

    #[test]
    fn strings_take_their_prefixes_and_escapes() {
        assert_eq!(
            names(r#"rb"a\n" f"x" 'b\'c'"#),
            [
                Tok::Str(Some(r"a\n".to_owned())),
                Tok::Str(None),
                Tok::Str(Some("b'c".to_owned())),
            ]
        );
    }

    #[test]
    fn brackets_and_continuations_join_lines() {
        let tokens = lex("a = (1,\n 2)\nb = 1 + \\\n 2\nc\n");
        let firsts: Vec<_> = tokens
            .iter()
            .filter(|token| token.first)
            .map(|token| (token.tok.clone(), token.line))
            .collect();
        assert_eq!(
            firsts,
            [
                (Tok::Name("a".to_owned()), 1),
                (Tok::Name("b".to_owned()), 3),
                (Tok::Name("c".to_owned()), 5),
            ]
        );
    }
}
