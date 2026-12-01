//! The Rust sites of the gate paths rule: a small lexer that skips line and nested block
//! comments, keeps `// gate-inputs:` markers with their lines, reads strings, byte strings and raw
//! strings as tokens and tells char literals from lifetimes, and the scanner over its tokens.
//!
//! [`scan`] gives a file's path chains, its functions, its markers, its `build/target` literals
//! and whether it runs an interpreter. A chain starts at a `CARGO_MANIFEST_DIR` use (`env!`,
//! `option_env!`, `var` or `var_os` of it, alone or inside `Path::new(…)`, `PathBuf::from(…)` or
//! `concat!(…)`), at a literal `include_str!`, `include_bytes!`, `Path::new` or `PathBuf::from`,
//! at a call followed by a step, or at any other `.join("<lit>")`. Its steps are `.join("<lit>")`
//! and `.parent()`; `.unwrap()`, `.expect(…)`, `?`, `.to_path_buf()` and `.as_path()` pass
//! through.

use std::collections::{BTreeMap, HashSet};

/// The variable whose uses are chains.
const MANIFEST: &str = "CARGO_MANIFEST_DIR";

/// The programs that make a test file run scripts.
const INTERPRETERS: [&str; 4] = ["python3", "python", "bash", "sh"];

/// The tokens that end a chain that nothing else follows.
const ENDS: [char; 5] = [';', ')', ',', '}', ']'];

/// One token.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    /// An identifier or a keyword.
    Ident(String),
    /// A string literal's value.
    Str(String),
    /// A punctuation character.
    Punct(char),
    /// Anything else: a number, a char literal or a lifetime.
    Other,
}

/// Where a chain starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Start {
    /// The crate directory, at a `CARGO_MANIFEST_DIR` use.
    Manifest,
    /// What a call of the named function returns.
    Call(String),
    /// The directory of the file the chain is in.
    Site,
}

/// One step of a chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// A literal joined, with its line.
    Join {
        /// The literal.
        literal: String,
        /// Its line, from 1.
        line: usize,
    },
    /// `.parent()`.
    Parent,
}

/// A path chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Chain {
    /// The line of its start, from 1.
    pub(super) line: usize,
    pub(super) start: Start,
    pub(super) steps: Vec<Step>,
    /// Whether nothing but a closing bracket, `,` or `;` follows it.
    pub(super) whole: bool,
    /// Whether it is a literal `include_str!` or `include_bytes!`, or a `concat!` that is the
    /// argument of one.
    pub(super) include: bool,
    /// For a [`Start::Manifest`] chain, whether a marker stands for the use.
    pub(super) marked: bool,
    /// Whether it starts inside a `#[cfg(test)]` module or function.
    pub(super) test: bool,
    /// The line of the marker on its start's line, or else on the run of comment-only lines
    /// directly above its statement, if one sits there.
    pub(super) marker: Option<usize>,
    /// The index of the token after it.
    end: usize,
}

/// A function with a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Function {
    pub(super) name: String,
    /// The index of the chain that is its body's tail expression, if one is.
    pub(super) returns: Option<usize>,
}

/// What [`scan`] finds in one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Scan {
    pub(super) chains: Vec<Chain>,
    pub(super) functions: Vec<Function>,
    /// Every marker by line, with its globs; none for `none`.
    pub(super) markers: BTreeMap<usize, Vec<String>>,
    /// The `build/target` literals with their lines.
    pub(super) targets: Vec<(usize, String)>,
    /// Whether the file holds `Command::new` of an interpreter.
    pub(super) runs: bool,
    /// The first and last lines of each `#[cfg(test)]` module or function body.
    pub(super) tests: Vec<(usize, usize)>,
}

/// The tokens of a file and where its comments are.
struct Lexed {
    tokens: Vec<(Tok, usize)>,
    /// The lines with a comment.
    comments: HashSet<usize>,
    /// The markers by line.
    markers: BTreeMap<usize, Vec<String>>,
}

/// The chains, functions, markers, `build/target` literals and interpreter runs of `text`.
pub(super) fn scan(text: &str) -> Scan {
    let lexed = lex(text);
    let scanner = Scanner {
        tokens: &lexed.tokens,
        lexed: &lexed,
        code: lexed.tokens.iter().map(|(_, line)| *line).collect(),
    };
    let bodies = scanner.functions();
    let tests = scanner.tests();
    let mut claimed = HashSet::new();
    let mut chains: Vec<Chain> = Vec::new();
    for index in 0..lexed.tokens.len() {
        if claimed.contains(&index) {
            continue;
        }
        let Some(mut chain) = scanner.chain(index, &mut claimed) else {
            continue;
        };
        if chain.start == Start::Manifest {
            chain.marked = scanner.marked(index, &bodies);
        }
        chain.marker = scanner.statement_marker(index);
        chain.test = tests
            .iter()
            .any(|(open, close)| *open < index && index < *close);
        chains.push(chain);
    }
    let functions = bodies
        .iter()
        .map(|body| Function {
            name: body.name.clone(),
            returns: chains.iter().position(|chain| chain.end == body.close),
        })
        .collect();
    let targets = lexed
        .tokens
        .iter()
        .filter_map(|(tok, line)| match tok {
            Tok::Str(value) if build_target(value) => Some((*line, value.clone())),
            _ => None,
        })
        .collect();
    let runs = (0..lexed.tokens.len()).any(|index| {
        scanner.path_call(index, "Command", "new")
            && scanner
                .string(index + 5)
                .is_some_and(|program| INTERPRETERS.contains(&program))
            && scanner.punct(index + 6, ')')
    });
    Scan {
        chains,
        functions,
        markers: lexed.markers.clone(),
        targets,
        runs,
        tests: tests
            .iter()
            .map(|(open, close)| (scanner.line(*open), scanner.line(*close)))
            .collect(),
    }
}

/// Whether `value` has no whitespace and its path parts hold `build` followed by `target`.
fn build_target(value: &str) -> bool {
    !value.contains(char::is_whitespace)
        && value
            .split('/')
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| pair == ["build", "target"])
}

/// A function's name, its body's braces and whether a marker stands above it.
struct Body {
    name: String,
    open: usize,
    close: usize,
    marked: bool,
}

/// The tokens of one file.
struct Scanner<'t> {
    tokens: &'t [(Tok, usize)],
    lexed: &'t Lexed,
    /// The lines with a token.
    code: HashSet<usize>,
}

impl Scanner<'_> {
    fn tok(&self, index: usize) -> Option<&Tok> {
        self.tokens.get(index).map(|(tok, _)| tok)
    }

    fn line(&self, index: usize) -> usize {
        self.tokens.get(index).map_or(0, |(_, line)| *line)
    }

    fn punct(&self, index: usize, c: char) -> bool {
        self.tok(index) == Some(&Tok::Punct(c))
    }

    fn ident(&self, index: usize, names: &[&str]) -> bool {
        matches!(self.tok(index), Some(Tok::Ident(name)) if names.contains(&name.as_str()))
    }

    fn string(&self, index: usize) -> Option<&str> {
        match self.tok(index) {
            Some(Tok::Str(value)) => Some(value),
            _ => None,
        }
    }

    /// Whether `Type::name(` starts at `index`.
    fn path_call(&self, index: usize, ty: &str, name: &str) -> bool {
        self.ident(index, &[ty])
            && self.punct(index + 1, ':')
            && self.punct(index + 2, ':')
            && self.ident(index + 3, &[name])
            && self.punct(index + 4, '(')
    }

    /// The index of the bracket that closes the one at `open`.
    fn close(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for index in open..self.tokens.len() {
            match self.tok(index) {
                Some(Tok::Punct('(' | '[' | '{')) => depth += 1,
                Some(Tok::Punct(')' | ']' | '}')) => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index);
                    }
                }
                _ if depth == 0 => return None,
                _ => {}
            }
        }
        None
    }

    /// The index of the bracket that opens the one closed at `close`.
    fn open(&self, close: usize) -> Option<usize> {
        let mut depth = 0usize;
        for index in (0..=close).rev() {
            match self.tok(index) {
                Some(Tok::Punct(')' | ']' | '}')) => depth += 1,
                Some(Tok::Punct('(' | '[' | '{')) => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The index after a `CARGO_MANIFEST_DIR` use at `index`.
    fn manifest(&self, index: usize) -> Option<usize> {
        if self.ident(index, &["env", "option_env"])
            && self.punct(index + 1, '!')
            && self.punct(index + 2, '(')
            && self.string(index + 3) == Some(MANIFEST)
            && self.punct(index + 4, ')')
        {
            return Some(index + 5);
        }
        let method = index > 0 && self.punct(index - 1, '.');
        (!method
            && self.ident(index, &["var", "var_os"])
            && self.punct(index + 1, '(')
            && self.string(index + 2) == Some(MANIFEST)
            && self.punct(index + 3, ')'))
        .then_some(index + 4)
    }

    /// The index after the steps that pass through at `at`.
    fn through(&self, mut at: usize) -> usize {
        loop {
            if self.punct(at, '?') {
                at += 1;
            } else if self.punct(at, '.')
                && self.ident(at + 1, &["unwrap", "to_path_buf", "as_path"])
                && self.punct(at + 2, '(')
                && self.punct(at + 3, ')')
            {
                at += 4;
            } else if self.punct(at, '.')
                && self.ident(at + 1, &["expect"])
                && self.punct(at + 2, '(')
                && let Some(close) = self.close(at + 2)
            {
                at = close + 1;
            } else {
                return at;
            }
        }
    }

    /// The steps from `at`, claiming their tokens, and the index after them.
    fn steps(&self, mut at: usize, claimed: &mut HashSet<usize>) -> (Vec<Step>, usize) {
        let mut steps = Vec::new();
        loop {
            at = self.through(at);
            if !self.punct(at, '.') || !self.punct(at + 2, '(') {
                return (steps, at);
            }
            if self.ident(at + 1, &["join"])
                && let Some(literal) = self.string(at + 3)
                && self.punct(at + 4, ')')
            {
                claimed.insert(at);
                steps.push(Step::Join {
                    literal: literal.to_owned(),
                    line: self.line(at + 3),
                });
                at += 5;
            } else if self.ident(at + 1, &["parent"]) && self.punct(at + 3, ')') {
                steps.push(Step::Parent);
                at += 4;
            } else {
                return (steps, at);
            }
        }
    }

    /// The chain that starts at `index`, claiming its tokens.
    fn chain(&self, index: usize, claimed: &mut HashSet<usize>) -> Option<Chain> {
        let line = self.line(index);
        let mut include = false;
        let mut sealed = false;
        let (start, mut steps, after) = if self.ident(index, &["include_str", "include_bytes"])
            && self.punct(index + 1, '!')
            && self.punct(index + 2, '(')
            && let Some(literal) = self.string(index + 3)
        {
            let close = index + 4 + usize::from(self.punct(index + 4, ','));
            if !self.punct(close, ')') {
                return None;
            }
            include = true;
            sealed = true;
            let step = Step::Join {
                literal: literal.to_owned(),
                line,
            };
            (Start::Site, vec![step], close + 1)
        } else if self.path_call(index, "Path", "new") || self.path_call(index, "PathBuf", "from") {
            let open = index + 4;
            if let Some(literal) = self.string(open + 1)
                && self.punct(open + 2, ')')
            {
                let step = Step::Join {
                    literal: literal.to_owned(),
                    line: self.line(open + 1),
                };
                (Start::Site, vec![step], open + 3)
            } else {
                let mut used = open + 1;
                while self.punct(used + 1, ':') && self.punct(used + 2, ':') {
                    used += 3;
                }
                let after = self.manifest(used)?;
                let close = self.through(after);
                if !self.punct(close, ')') {
                    return None;
                }
                claimed.insert(used);
                (Start::Manifest, Vec::new(), close + 1)
            }
        } else if self.ident(index, &["concat"])
            && self.punct(index + 1, '!')
            && self.punct(index + 2, '(')
            && let Some(mut at) = self.manifest(index + 3)
        {
            claimed.insert(index + 3);
            let close = self.close(index + 2)?;
            let mut literal = String::new();
            let mut literal_line = line;
            let mut open = false;
            while at < close {
                if self.punct(at, ',') {
                    at += 1;
                } else if let Some(text) = self.string(at) {
                    literal.push_str(text);
                    literal_line = self.line(at);
                    at += 1;
                } else {
                    open = true;
                    break;
                }
            }
            let steps = if literal.is_empty() {
                Vec::new()
            } else {
                vec![Step::Join {
                    literal: literal.trim_start_matches('/').to_owned(),
                    line: literal_line,
                }]
            };
            let embedded = index >= 3
                && self.punct(index - 1, '(')
                && self.punct(index - 2, '!')
                && self.ident(index - 3, &["include_str", "include_bytes"]);
            return Some(Chain {
                line,
                start: Start::Manifest,
                steps,
                whole: !open && self.ends(close + 1),
                include: embedded,
                marked: false,
                test: false,
                marker: None,
                end: close + 1,
            });
        } else if let Some(after) = self.manifest(index) {
            (Start::Manifest, Vec::new(), after)
        } else if let Some(Tok::Ident(name)) = self.tok(index)
            && self.punct(index + 1, '(')
            && !(index > 0
                && (self.punct(index - 1, '.')
                    || self.punct(index - 1, ':')
                    || self.ident(index - 1, &["fn"])))
            && let Some(close) = self.close(index + 1)
            && !self.steps(close + 1, &mut HashSet::new()).0.is_empty()
        {
            (Start::Call(name.clone()), Vec::new(), close + 1)
        } else if self.punct(index, '.') && self.ident(index + 1, &["join"]) {
            let (steps, end) = self.steps(index, claimed);
            if steps.is_empty() {
                return None;
            }
            return Some(Chain {
                line,
                start: Start::Site,
                whole: self.ends(end),
                steps,
                include: false,
                marked: false,
                test: false,
                marker: None,
                end,
            });
        } else {
            return None;
        };
        let (more, end) = if sealed {
            (Vec::new(), after)
        } else {
            self.steps(after, claimed)
        };
        steps.extend(more);
        Some(Chain {
            line,
            start,
            steps,
            whole: self.ends(end),
            include,
            marked: false,
            test: false,
            marker: None,
            end,
        })
    }

    /// Whether nothing but a closing bracket, `,` or `;` follows at `at`.
    fn ends(&self, at: usize) -> bool {
        match self.tok(at) {
            None => true,
            Some(Tok::Punct(c)) => ENDS.contains(c),
            _ => false,
        }
    }

    /// Whether a marker sits on a comment-only line in `from..to`, or on the run of comment-only
    /// lines directly above `from`.
    fn marker_above(&self, from: usize, to: usize) -> bool {
        self.marker_line_above(from, to).is_some()
    }

    /// The line of the marker [`Self::marker_above`] finds, if any.
    fn marker_line_above(&self, from: usize, to: usize) -> Option<usize> {
        let comment_only =
            |line: usize| self.lexed.comments.contains(&line) && !self.code.contains(&line);
        let marker = |line: &usize| self.lexed.markers.contains_key(line) && comment_only(*line);
        if let Some(line) = (from..to).find(marker) {
            return Some(line);
        }
        let mut line = from;
        while line > 1 && comment_only(line - 1) {
            line -= 1;
            if marker(&line) {
                return Some(line);
            }
        }
        None
    }

    /// The line of the marker on the line of the token at `index`, or else on the run of
    /// comment-only lines directly above its statement.
    fn statement_marker(&self, index: usize) -> Option<usize> {
        let line = self.line(index);
        if self.lexed.markers.contains_key(&line) {
            return Some(line);
        }
        let start = (0..index)
            .rev()
            .find(|at| self.punct(*at, ';') || self.punct(*at, '{') || self.punct(*at, '}'))
            .map_or(0, |at| at + 1);
        self.marker_line_above(self.line(start), self.line(start))
    }

    /// The functions with a body, each with whether a marker stands above it.
    fn functions(&self) -> Vec<Body> {
        let mut out = Vec::new();
        for index in 0..self.tokens.len() {
            let (true, Some(Tok::Ident(name))) = (self.ident(index, &["fn"]), self.tok(index + 1))
            else {
                continue;
            };
            let Some(open) = (index + 2..self.tokens.len())
                .find(|at| self.punct(*at, '{') || self.punct(*at, ';'))
                .filter(|at| self.punct(*at, '{'))
            else {
                continue;
            };
            let Some(close) = self.close(open) else {
                continue;
            };
            let start = self.item_start(index);
            out.push(Body {
                name: name.clone(),
                open,
                close,
                marked: self.marker_above(self.line(start), self.line(index)),
            });
        }
        out
    }

    /// The braces of each `#[cfg(test)]` item's body: a `mod NAME {…}` or a function, after any
    /// further attributes and qualifiers.
    fn tests(&self) -> Vec<(usize, usize)> {
        const QUALIFIERS: [&str; 6] = ["pub", "const", "async", "unsafe", "extern", "crate"];
        let mut out = Vec::new();
        for index in 0..self.tokens.len() {
            let cfg_test = self.punct(index, '#')
                && self.punct(index + 1, '[')
                && self.ident(index + 2, &["cfg"])
                && self.punct(index + 3, '(')
                && self.ident(index + 4, &["test"])
                && self.punct(index + 5, ')')
                && self.punct(index + 6, ']');
            if !cfg_test {
                continue;
            }
            let mut at = index + 7;
            loop {
                let skip = if self.punct(at, '#') && self.punct(at + 1, '[') {
                    self.close(at + 1)
                } else if self.punct(at, '(') && at > 0 && self.ident(at - 1, &["pub"]) {
                    self.close(at)
                } else if self.ident(at, &QUALIFIERS) {
                    Some(at)
                } else {
                    None
                };
                match skip {
                    Some(last) => at = last + 1,
                    None => break,
                }
            }
            let open = if self.ident(at, &["mod"]) && self.punct(at + 2, '{') {
                Some(at + 2)
            } else if self.ident(at, &["fn"]) {
                (at + 1..self.tokens.len())
                    .find(|at| self.punct(*at, '{') || self.punct(*at, ';'))
                    .filter(|at| self.punct(*at, '{'))
            } else {
                None
            };
            if let Some(open) = open
                && let Some(close) = self.close(open)
            {
                out.push((open, close));
            }
        }
        out
    }

    /// The first token of the item whose `fn` is at `index`: back over qualifiers, a `pub(…)`
    /// and attributes.
    fn item_start(&self, mut index: usize) -> usize {
        const QUALIFIERS: [&str; 5] = ["pub", "const", "async", "unsafe", "extern"];
        while index > 0 {
            let before = index - 1;
            if self.ident(before, &QUALIFIERS) || self.string(before).is_some() {
                index = before;
            } else if self.punct(before, ']') || self.punct(before, ')') {
                let Some(open) = self.open(before) else {
                    break;
                };
                let attribute = self.punct(before, ']') && self.punct(open.wrapping_sub(1), '#');
                let visibility =
                    self.punct(before, ')') && self.ident(open.wrapping_sub(1), &["pub"]);
                if !(attribute || visibility) {
                    break;
                }
                index = open - 1;
            } else {
                break;
            }
        }
        index
    }

    /// Whether a marker stands for the use at `index`: on its line, above its statement, or
    /// above a function whose body holds it.
    fn marked(&self, index: usize, bodies: &[Body]) -> bool {
        self.statement_marker(index).is_some()
            || bodies
                .iter()
                .any(|body| body.marked && body.open < index && index < body.close)
    }
}

/// The tokens of `text`, each with its line from 1, the lines with a comment and the markers.
fn lex(text: &str) -> Lexed {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut comments = HashSet::new();
    let mut markers = BTreeMap::new();
    let mut i = 0;
    let mut line = 1;
    let lines = |from: usize, to: usize| chars[from..to].iter().filter(|c| **c == '\n').count();
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let start = i;
        let start_line = line;
        let tok = if c.is_whitespace() {
            i += 1;
            None
        } else if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            let comment: String = chars[start + 2..i].iter().collect();
            if let Some(globs) = comment.trim_start().strip_prefix("gate-inputs:") {
                markers.insert(line, marker(globs));
            }
            comments.insert(line);
            None
        } else if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            comments.extend(line..=line + lines(start, i));
            None
        } else if let Some(value) = raw(&chars, &mut i) {
            Some(Tok::Str(value))
        } else if c == '"' || (matches!(c, 'b' | 'c') && next == Some('"')) {
            if c != '"' {
                i += 1;
            }
            Some(Tok::Str(quoted(&chars, &mut i)))
        } else if c == '\'' || (c == 'b' && next == Some('\'')) {
            if c == 'b' {
                i += 1;
            }
            char_or_lifetime(&chars, &mut i);
            Some(Tok::Other)
        } else if c.is_alphabetic() || c == '_' {
            if c == 'r' && next == Some('#') {
                i += 2;
            }
            let from = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            Some(Tok::Ident(chars[from..i].iter().collect()))
        } else if c.is_ascii_digit() {
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            Some(Tok::Other)
        } else {
            i += 1;
            Some(Tok::Punct(c))
        };
        line += lines(start, i);
        if let Some(tok) = tok {
            tokens.push((tok, start_line));
        }
    }
    Lexed {
        tokens,
        comments,
        markers,
    }
}

/// The globs of a marker's text after `gate-inputs:`; none for `none`.
fn marker(text: &str) -> Vec<String> {
    let text = text.trim();
    if text == "none" {
        return Vec::new();
    }
    text.split(',')
        .map(str::trim)
        .filter(|glob| !glob.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The raw string `r"…"`, `r#"…"#`, `br…` or `cr…` at `chars[*i]`, read to its end; `None`, with
/// `*i` unchanged, when none starts there.
fn raw(chars: &[char], i: &mut usize) -> Option<String> {
    let mut at = *i;
    if matches!(chars.get(at), Some('b' | 'c')) {
        at += 1;
    }
    if chars.get(at) != Some(&'r') {
        return None;
    }
    at += 1;
    let mut hashes = 0;
    while chars.get(at) == Some(&'#') {
        hashes += 1;
        at += 1;
    }
    if chars.get(at) != Some(&'"') {
        return None;
    }
    at += 1;
    let from = at;
    while at < chars.len() {
        if chars[at] == '"'
            && chars[at + 1..]
                .iter()
                .take(hashes)
                .filter(|c| **c == '#')
                .count()
                == hashes
        {
            let value = chars[from..at].iter().collect();
            *i = at + 1 + hashes;
            return Some(value);
        }
        at += 1;
    }
    *i = chars.len();
    Some(chars[from..].iter().collect())
}

/// The string `"…"` at `chars[*i]` with its escapes taken, read to its end.
fn quoted(chars: &[char], i: &mut usize) -> String {
    *i += 1;
    let mut value = String::new();
    while *i < chars.len() {
        let c = chars[*i];
        *i += 1;
        match c {
            '"' => break,
            '\\' => {
                let Some(&next) = chars.get(*i) else {
                    break;
                };
                *i += 1;
                match next {
                    'n' => value.push('\n'),
                    't' => value.push('\t'),
                    'r' => value.push('\r'),
                    '0' => value.push('\0'),
                    '\n' => {
                        while chars.get(*i).is_some_and(|c| c.is_whitespace()) {
                            *i += 1;
                        }
                    }
                    other => value.push(other),
                }
            }
            other => value.push(other),
        }
    }
    value
}

/// Skips the char literal or the lifetime at the `'` at `chars[*i]`.
fn char_or_lifetime(chars: &[char], i: &mut usize) {
    *i += 1;
    match chars.get(*i) {
        Some('\\') => {
            *i += 2;
            while *i < chars.len() && chars[*i] != '\'' && chars[*i] != '\n' {
                *i += 1;
            }
            *i += 1;
        }
        Some(_) if chars.get(*i + 1) == Some(&'\'') => *i += 2,
        _ => {
            while *i < chars.len() && (chars[*i].is_alphanumeric() || chars[*i] == '_') {
                *i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_literals_and_lifetimes() {
        let tokens: Vec<Tok> = lex(r#"fn f<'a>(x: &'a str) -> char { '"' } "s""#)
            .tokens
            .into_iter()
            .map(|(tok, _)| tok)
            .collect();
        assert_eq!(tokens.last(), Some(&Tok::Str("s".to_owned())));
        assert!(!tokens.contains(&Tok::Str(String::new())));
    }

    #[test]
    fn a_marker_comment_is_kept_with_its_line() {
        let lexed =
            lex("let a = 1;\n// gate-inputs: docs/**, api/x.proto\n/// gate-inputs: none\n");
        assert_eq!(
            lexed.markers,
            BTreeMap::from([(2, vec!["docs/**".to_owned(), "api/x.proto".to_owned()])])
        );
        assert!(lexed.comments.contains(&3) && !lexed.comments.contains(&1));
    }

    #[test]
    fn a_parent_step_passes_through_unwrap() {
        let scan =
            scan(r#"let p = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("x");"#);
        assert_eq!(scan.chains.len(), 1);
        let chain = &scan.chains[0];
        assert_eq!(chain.start, Start::Manifest);
        assert!(chain.whole);
        assert_eq!(
            chain.steps,
            [
                Step::Parent,
                Step::Join {
                    literal: "x".to_owned(),
                    line: 1
                }
            ]
        );
    }

    #[test]
    fn a_concat_chain_joins_its_literals() {
        let scan = scan(
            "const S: &str = concat!(\n    env!(\"CARGO_MANIFEST_DIR\"),\n    \"/a/\", \"b.txt\"\n);",
        );
        assert_eq!(scan.chains.len(), 1);
        assert_eq!(
            scan.chains[0].steps,
            [Step::Join {
                literal: "a/b.txt".to_owned(),
                line: 3
            }]
        );
        assert!(scan.chains[0].whole);
    }
}
