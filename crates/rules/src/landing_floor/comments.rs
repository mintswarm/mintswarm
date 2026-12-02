//! Which lines of a file hold only a comment, by the comment rule of the file's language: the
//! lines the production line count leaves out.
//!
//! **The line model.** A text's lines are git's lines: one per `\n` byte, plus one when the text
//! is not empty and does not end in `\n`. A trailing `\r` is not part of a line's content.
//! [`comment_only`] gives exactly one flag per such line.
//!
//! **The rule.** A line is comment-only when it holds at least one non-whitespace character and
//! every non-whitespace character is part of a comment, delimiters included. These lines are not
//! comment-only: a code line with a trailing comment, a blank or whitespace-only line (even
//! inside a block comment), and every line of a file of no known language.
//!
//! - **Block comments:** every non-blank line wholly inside a block comment is comment-only,
//!   the opener's line and the closer's line included when they hold nothing else. A line with
//!   code before an opener or after a closer is not. Rust and SQL blocks nest. The block state is
//!   carried through the whole file, which is lexed from its first line.
//! - **Strings are not comments:** a comment marker inside a string, raw string, template
//!   literal, heredoc or YAML block scalar is content. Python docstrings are strings. Rust `///`,
//!   `//!`, `/** */` and `/*! */` are comments.
//! - A `#!` first line is not comment-only in any family whose comments start with `#`.
//!
//! **Families**, by the path's name or extension, then by the shebang of a file whose name has no
//! extension (an interpreter named directly or through `env`, `env -S` included):
//!
//! - Rust `.rs`: `//`, nested `/* */`, strings across lines, raw strings `r#"…"#`, and byte
//!   and C strings with their raw forms (`br#"…"#`, `cr#"…"#`); `r#type` opens nothing, and a
//!   `'` opens a char literal only when an escape, or one character then `'`, follows it.
//! - TypeScript and JavaScript `.ts .tsx .mts .cts .js .jsx .mjs .cjs`: `//`, `/* */`, `'` and
//!   `"` strings ending on their line, and template literals across lines, each `${` opening an
//!   expression lexed as code up to its matching `}`.
//! - Protobuf `.proto`: `//`, `/* */`, `'` and `"` strings.
//! - Python `.py` and a `python` shebang: `#` outside strings; `'` and `"` strings end on their
//!   line, triple-quoted strings run across lines.
//! - Shell `.sh .bash` and an `sh`, `bash` or `zsh` shebang: `#` at the start of a word (at the
//!   line's start, or after whitespace, `;`, `&`, `|`, `(` or `)`); `'`, `"` and `$'…'` quotes
//!   across lines; `<<WORD`, `<<-WORD`, `<<'WORD'` and `<<"WORD"` heredocs, but no heredoc for a
//!   `<<<` herestring or a `<<` inside quotes or arithmetic `(( ))`.
//! - TOML `.toml`: `#` outside strings; `"` and `'` strings end on their line, `"""` and `'''`
//!   strings run across lines.
//! - YAML `.yaml .yml`: `#` at the line's start or after whitespace; `'` and `"` quoted scalars,
//!   across lines, only where a scalar starts (at the line's start, or after `- `, `: `, `[`,
//!   `{` or `,`); a `|` or `>` block scalar holds the following blank lines and lines more
//!   indented than its opener's line.
//! - Name-matched configs, with no string state, where a line is comment-only when its first
//!   non-blank character is `#`: `Dockerfile`, `Dockerfile.*`, `*.Dockerfile`, `Makefile`,
//!   `*.mk`, `CODEOWNERS`, `VENDOR`, `.gitignore`, `.gitattributes`, `.dockerignore`,
//!   `.prettierignore` and `.shellcheckrc`; and `.editorconfig`, `*.service`, `*.socket` and
//!   `*.timer`, where `;` marks a comment too.
//! - SQL `.sql`: `--`, nested `/* */`, `'…'` with `''` (and backslash escapes after an `E` or
//!   `e` prefix), `"…"` identifiers and `$tag$…$tag$` dollar quotes.
//! - Markup `.md .html .htm .xml .plist .svg`: only `<!-- … -->`. In Markdown a `<!--` opens
//!   nothing inside a fenced block (```` ``` ```` or `~~~`, indented up to three spaces beyond
//!   the content column of the list item it sits in), an indented code block (four spaces or a
//!   tab beyond that column, after a blank line or at the start) or a code span. An unclosed
//!   code span runs on to the next lines until its closing backticks, a blank line or a fence
//!   opener, so a stray backtick makes the rest of its paragraph content.
//! - Every other file, JSON included, has no comments: [`comment_only`] gives `None`.

use std::collections::VecDeque;

/// The comment family of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Rust,
    Script,
    Proto,
    Python,
    Shell,
    Toml,
    Yaml,
    /// A name-matched config whose comments start with `#`.
    Hash,
    /// A name-matched config whose comments start with `#` or `;`.
    HashSemicolon,
    Sql,
    Markdown,
    Markup,
}

impl Family {
    /// Whether the family's comments start with `#`, so that a `#!` first line is code.
    fn hashes(self) -> bool {
        matches!(
            self,
            Family::Python
                | Family::Shell
                | Family::Toml
                | Family::Yaml
                | Family::Hash
                | Family::HashSemicolon
        )
    }
}

/// The lines of `text` by the line model, each without its `\n` and trailing `\r`.
pub fn git_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// How many lines `bytes` holds by the line model, whatever its encoding.
pub fn line_count(bytes: &[u8]) -> u64 {
    let newlines = bytes.iter().filter(|b| **b == b'\n').count();
    let unterminated = usize::from(bytes.last().is_some_and(|b| *b != b'\n'));
    u64::try_from(newlines + unterminated).unwrap_or(u64::MAX)
}

/// One flag per line of `text`, set where the line holds only a comment by the rule of the
/// family `path` names (or, for a path without an extension, the shebang names); `None` when the
/// language is not known.
pub fn comment_only(path: &str, text: &str) -> Option<Vec<bool>> {
    let lines = git_lines(text);
    let family = family(path, lines.first().copied())?;
    let chars: Vec<Vec<char>> = lines.iter().map(|line| line.chars().collect()).collect();
    let mut flags = match family {
        Family::Rust => run(&mut CLike::new(Lang::Rust), &chars),
        Family::Script => run(&mut CLike::new(Lang::Script), &chars),
        Family::Proto => run(&mut CLike::new(Lang::Proto), &chars),
        Family::Python => run(&mut Hashed::new(true), &chars),
        Family::Toml => run(&mut Hashed::new(false), &chars),
        Family::Shell => run(&mut Shell::default(), &chars),
        Family::Yaml => run(&mut Yaml::default(), &chars),
        Family::Hash => run(&mut LineStart { semicolon: false }, &chars),
        Family::HashSemicolon => run(&mut LineStart { semicolon: true }, &chars),
        Family::Sql => run(&mut Sql::default(), &chars),
        Family::Markdown => run(&mut Markup::new(true), &chars),
        Family::Markup => run(&mut Markup::new(false), &chars),
    };
    if family.hashes() && lines.first().is_some_and(|line| line.starts_with("#!")) {
        flags[0] = false;
    }
    Some(flags)
}

/// The family of `path`, by its name, then its extension, then, for a name without an
/// extension, the shebang on its `first` line.
fn family(path: &str, first: Option<&str>) -> Option<Family> {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "Dockerfile" | "Makefile" | "CODEOWNERS" | "VENDOR" | ".gitignore" | ".gitattributes"
        | ".dockerignore" | ".prettierignore" | ".shellcheckrc" => return Some(Family::Hash),
        ".editorconfig" => return Some(Family::HashSemicolon),
        _ => {}
    }
    if name.starts_with("Dockerfile.") || name.ends_with(".Dockerfile") {
        return Some(Family::Hash);
    }
    let Some((_, extension)) = name.rsplit_once('.') else {
        return first.and_then(shebang);
    };
    Some(match extension {
        "rs" => Family::Rust,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Family::Script,
        "proto" => Family::Proto,
        "py" => Family::Python,
        "sh" | "bash" => Family::Shell,
        "toml" => Family::Toml,
        "yaml" | "yml" => Family::Yaml,
        "mk" => Family::Hash,
        "service" | "socket" | "timer" => Family::HashSemicolon,
        "sql" => Family::Sql,
        "md" => Family::Markdown,
        "html" | "htm" | "xml" | "plist" | "svg" => Family::Markup,
        _ => return None,
    })
}

/// The family a `#!` line's interpreter names, directly or through `env`.
fn shebang(first: &str) -> Option<Family> {
    let mut words = first.strip_prefix("#!")?.split_whitespace();
    let base = |word: &str| word.rsplit('/').next().unwrap_or(word).to_owned();
    let mut program = base(words.next()?);
    if program == "env" {
        program = base(words.find(|word| !word.starts_with('-') && !word.contains('='))?);
    }
    let python = program
        .strip_prefix("python")
        .is_some_and(|version| version.chars().all(|c| c.is_ascii_digit() || c == '.'));
    if python {
        return Some(Family::Python);
    }
    matches!(program.as_str(), "sh" | "bash" | "zsh").then_some(Family::Shell)
}

/// What one line holds outside whitespace: code, comment, or both.
#[derive(Default)]
struct Marks {
    code: bool,
    comment: bool,
}

impl Marks {
    fn code(&mut self, c: char) {
        self.code |= !c.is_whitespace();
    }

    fn codes(&mut self, chars: &[char]) {
        chars.iter().for_each(|c| self.code(*c));
    }

    fn comment(&mut self, c: char) {
        self.comment |= !c.is_whitespace();
    }

    fn comments(&mut self, chars: &[char]) {
        chars.iter().for_each(|c| self.comment(*c));
    }

    fn flag(&self) -> bool {
        self.comment && !self.code
    }
}

/// A lexer that carries its state from one line to the next.
trait Lexer {
    fn line(&mut self, line: &[char], marks: &mut Marks);
}

fn run(lexer: &mut impl Lexer, lines: &[Vec<char>]) -> Vec<bool> {
    lines
        .iter()
        .map(|line| {
            let mut marks = Marks::default();
            lexer.line(line, &mut marks);
            marks.flag()
        })
        .collect()
}

fn is_ident(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Whether `line` holds `pattern` at `at`.
fn holds(line: &[char], at: usize, pattern: &str) -> bool {
    let mut i = at;
    for p in pattern.chars() {
        if line.get(i) != Some(&p) {
            return false;
        }
        i += 1;
    }
    true
}

// --- C-like ---------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Script,
    Proto,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CMode {
    Code,
    Block(u32),
    Str(char),
    /// A Rust raw string closed by `"` and this many `#`.
    Raw(usize),
    Template,
}

struct CLike {
    lang: Lang,
    mode: CMode,
    /// For each open `${` expression, the depth of the braces opened inside it.
    braces: Vec<u32>,
}

impl CLike {
    fn new(lang: Lang) -> Self {
        CLike {
            lang,
            mode: CMode::Code,
            braces: Vec::new(),
        }
    }

    /// Lexes code at `i`, giving the index to go on from.
    fn code(&mut self, s: &[char], i: usize, m: &mut Marks) -> usize {
        let c = s[i];
        let next = s.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            m.comments(&s[i..]);
            return s.len();
        }
        if c == '/' && next == Some('*') {
            m.comments(&s[i..i + 2]);
            self.mode = CMode::Block(1);
            return i + 2;
        }
        m.code(c);
        let rust = self.lang == Lang::Rust;
        let script = self.lang == Lang::Script;
        match c {
            '"' => self.mode = CMode::Str('"'),
            '\'' if rust => return rust_char(s, i, m),
            '\'' => self.mode = CMode::Str('\''),
            '`' if script => self.mode = CMode::Template,
            '{' if script => {
                if let Some(depth) = self.braces.last_mut() {
                    *depth += 1;
                }
            }
            '}' if script => match self.braces.last().copied() {
                Some(0) => {
                    self.braces.pop();
                    self.mode = CMode::Template;
                }
                Some(_) => {
                    if let Some(depth) = self.braces.last_mut() {
                        *depth -= 1;
                    }
                }
                None => {}
            },
            'r' | 'b' | 'c' if rust && !is_ident(i.checked_sub(1).map(|p| s[p])) => {
                return self.rust_raw(s, i, m);
            }
            _ => {}
        }
        i + 1
    }

    /// Lexes a possible raw string opener `r#"`, `br#"` or `cr#"` at `i`.
    fn rust_raw(&mut self, s: &[char], i: usize, m: &mut Marks) -> usize {
        let mut j = i;
        if s[j] == 'b' || s[j] == 'c' {
            j += 1;
        }
        if s.get(j) != Some(&'r') {
            return i + 1;
        }
        j += 1;
        let hashes = s[j..].iter().take_while(|c| **c == '#').count();
        if s.get(j + hashes) != Some(&'"') {
            return i + 1;
        }
        m.codes(&s[i..=j + hashes]);
        self.mode = CMode::Raw(hashes);
        j + hashes + 1
    }
}

/// Lexes a Rust `'` at `i`: a char literal when an escape, or one character then `'`, follows,
/// else a lifetime or label.
fn rust_char(s: &[char], i: usize, m: &mut Marks) -> usize {
    if s.get(i + 1) == Some(&'\\') {
        if let Some(end) = (i + 3..s.len()).find(|k| s[*k] == '\'') {
            m.codes(&s[i..=end]);
            return end + 1;
        }
    } else if s.get(i + 1).is_some() && s.get(i + 2) == Some(&'\'') {
        m.codes(&s[i..i + 3]);
        return i + 3;
    }
    i + 1
}

impl Lexer for CLike {
    fn line(&mut self, s: &[char], m: &mut Marks) {
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            let next = s.get(i + 1).copied();
            match self.mode {
                CMode::Code => i = self.code(s, i, m),
                CMode::Block(depth) => {
                    if c == '*' && next == Some('/') {
                        m.comments(&s[i..i + 2]);
                        self.mode = if depth > 1 {
                            CMode::Block(depth - 1)
                        } else {
                            CMode::Code
                        };
                        i += 2;
                    } else if self.lang == Lang::Rust && c == '/' && next == Some('*') {
                        m.comments(&s[i..i + 2]);
                        self.mode = CMode::Block(depth + 1);
                        i += 2;
                    } else {
                        m.comment(c);
                        i += 1;
                    }
                }
                CMode::Str(quote) => {
                    m.code(c);
                    if c == '\\' {
                        i += 2;
                        continue;
                    }
                    if c == quote {
                        self.mode = CMode::Code;
                    }
                    i += 1;
                }
                CMode::Raw(hashes) => {
                    m.code(c);
                    let closes = c == '"'
                        && s.len() > i + hashes
                        && s[i + 1..=i + hashes].iter().all(|h| *h == '#');
                    if closes {
                        i += hashes + 1;
                        self.mode = CMode::Code;
                    } else {
                        i += 1;
                    }
                }
                CMode::Template => {
                    m.code(c);
                    if c == '\\' {
                        i += 2;
                    } else if c == '`' {
                        self.mode = CMode::Code;
                        i += 1;
                    } else if c == '$' && next == Some('{') {
                        self.braces.push(0);
                        self.mode = CMode::Code;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
        }
        if matches!(self.mode, CMode::Str(_)) && self.lang != Lang::Rust {
            self.mode = CMode::Code;
        }
    }
}

// --- Python and TOML --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum HMode {
    Code,
    Str(char),
    Triple(char),
}

/// `#` comments outside strings, with single-line and triple-quoted strings: Python, and TOML,
/// whose `'` strings take no escapes.
struct Hashed {
    mode: HMode,
    single_escapes: bool,
}

impl Hashed {
    fn new(single_escapes: bool) -> Self {
        Hashed {
            mode: HMode::Code,
            single_escapes,
        }
    }

    fn escapes(&self, quote: char) -> bool {
        quote == '"' || self.single_escapes
    }
}

impl Lexer for Hashed {
    fn line(&mut self, s: &[char], m: &mut Marks) {
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            match self.mode {
                HMode::Code => {
                    if c == '#' {
                        m.comments(&s[i..]);
                        break;
                    }
                    m.code(c);
                    if c == '"' || c == '\'' {
                        if s.get(i + 1) == Some(&c) && s.get(i + 2) == Some(&c) {
                            m.codes(&s[i..i + 3]);
                            self.mode = HMode::Triple(c);
                            i += 3;
                            continue;
                        }
                        self.mode = HMode::Str(c);
                    }
                    i += 1;
                }
                HMode::Str(quote) | HMode::Triple(quote) => {
                    m.code(c);
                    if c == '\\' && self.escapes(quote) {
                        i += 2;
                        continue;
                    }
                    if c == quote {
                        if self.mode == HMode::Str(quote) {
                            self.mode = HMode::Code;
                        } else if s.get(i + 1) == Some(&c) && s.get(i + 2) == Some(&c) {
                            m.codes(&s[i..i + 3]);
                            self.mode = HMode::Code;
                            i += 3;
                            continue;
                        }
                    }
                    i += 1;
                }
            }
        }
        if matches!(self.mode, HMode::Str(_)) {
            self.mode = HMode::Code;
        }
    }
}

// --- shell ----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ShMode {
    #[default]
    Code,
    Single,
    Double,
    Ansi,
    Heredoc,
}

#[derive(Default)]
struct Shell {
    mode: ShMode,
    /// The open parentheses of an arithmetic `(( ))`, zero outside one.
    arith: u32,
    /// The heredocs opened and not yet read: each word, and whether leading tabs are stripped.
    pending: VecDeque<(String, bool)>,
}

impl Shell {
    /// Lexes a `<<` at `i` outside quotes and arithmetic: a herestring or a heredoc opener.
    fn redirect(&mut self, s: &[char], i: usize, m: &mut Marks) -> usize {
        if s.get(i + 2) == Some(&'<') {
            m.codes(&s[i..i + 3]);
            return i + 3;
        }
        let mut j = i + 2;
        let strip = s.get(j) == Some(&'-');
        if strip {
            j += 1;
        }
        while s.get(j).is_some_and(|c| *c == ' ' || *c == '\t') {
            j += 1;
        }
        let mut word = String::new();
        while let Some(&c) = s.get(j) {
            if c == '\'' || c == '"' {
                j += 1;
                while let Some(&q) = s.get(j) {
                    j += 1;
                    if q == c {
                        break;
                    }
                    word.push(q);
                }
            } else if c == '\\' {
                if let Some(&escaped) = s.get(j + 1) {
                    word.push(escaped);
                }
                j += 2;
            } else if c.is_whitespace() || ";&|<>()".contains(c) {
                break;
            } else {
                word.push(c);
                j += 1;
            }
        }
        let j = j.min(s.len());
        m.codes(&s[i..j]);
        if !word.is_empty() {
            self.pending.push_back((word, strip));
        }
        j
    }
}

impl Lexer for Shell {
    fn line(&mut self, s: &[char], m: &mut Marks) {
        if self.mode == ShMode::Heredoc {
            m.codes(s);
            let line: String = s.iter().collect();
            if let Some((word, strip)) = self.pending.front() {
                let line = if *strip {
                    line.trim_start_matches('\t')
                } else {
                    &line
                };
                if line == word {
                    self.pending.pop_front();
                    if self.pending.is_empty() {
                        self.mode = ShMode::Code;
                    }
                }
            }
            return;
        }
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            let next = s.get(i + 1).copied();
            match self.mode {
                ShMode::Single => {
                    m.code(c);
                    if c == '\'' {
                        self.mode = ShMode::Code;
                    }
                    i += 1;
                }
                ShMode::Double | ShMode::Ansi => {
                    m.code(c);
                    let quote = if self.mode == ShMode::Double {
                        '"'
                    } else {
                        '\''
                    };
                    if c == '\\' {
                        i += 2;
                        continue;
                    }
                    if c == quote {
                        self.mode = ShMode::Code;
                    }
                    i += 1;
                }
                ShMode::Code | ShMode::Heredoc => {
                    let prev = i.checked_sub(1).map(|p| s[p]);
                    let word_start = prev.is_none_or(|p| p.is_whitespace() || ";&|()".contains(p));
                    if c == '#' && word_start {
                        m.comments(&s[i..]);
                        break;
                    }
                    m.code(c);
                    match c {
                        '\\' => i += 1,
                        '\'' => self.mode = ShMode::Single,
                        '"' => self.mode = ShMode::Double,
                        '$' if next == Some('\'') => {
                            m.code('\'');
                            self.mode = ShMode::Ansi;
                            i += 1;
                        }
                        '(' if next == Some('(') && self.arith == 0 => {
                            self.arith = 2;
                            i += 1;
                        }
                        '(' if self.arith > 0 => self.arith += 1,
                        ')' if self.arith > 0 => self.arith -= 1,
                        '<' if next == Some('<') && self.arith == 0 => {
                            i = self.redirect(s, i, m);
                            continue;
                        }
                        _ => {}
                    }
                    i += 1;
                }
            }
        }
        if self.mode == ShMode::Code && !self.pending.is_empty() {
            self.mode = ShMode::Heredoc;
        }
    }
}

// --- YAML -----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum YMode {
    #[default]
    Code,
    Single,
    Double,
    /// A block scalar whose opener's line has this indentation.
    Block(usize),
}

#[derive(Default)]
struct Yaml {
    mode: YMode,
}

/// Whether `rest`, what follows a `|` or `>`, makes it a block scalar header: indicators, then
/// nothing or whitespace and an optional comment.
fn block_header(rest: &[char]) -> bool {
    let indicators = rest
        .iter()
        .take_while(|c| **c == '-' || **c == '+' || c.is_ascii_digit())
        .count();
    let tail = &rest[indicators..];
    match tail.first() {
        None => true,
        Some(c) if c.is_whitespace() => tail
            .iter()
            .find(|c| !c.is_whitespace())
            .is_none_or(|c| *c == '#'),
        Some(_) => false,
    }
}

fn indentation(s: &[char]) -> usize {
    s.iter().take_while(|c| **c == ' ').count()
}

impl Lexer for Yaml {
    fn line(&mut self, s: &[char], m: &mut Marks) {
        if let YMode::Block(indent) = self.mode {
            if s.iter().all(|c| c.is_whitespace()) {
                return;
            }
            if indentation(s) > indent {
                m.codes(s);
                return;
            }
            self.mode = YMode::Code;
        }
        let indent = indentation(s);
        let mut start = true;
        let mut block = false;
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            let next = s.get(i + 1).copied();
            match self.mode {
                YMode::Single => {
                    m.code(c);
                    if c == '\'' {
                        if next == Some('\'') {
                            m.code('\'');
                            i += 2;
                            continue;
                        }
                        self.mode = YMode::Code;
                    }
                    i += 1;
                }
                YMode::Double => {
                    m.code(c);
                    if c == '\\' {
                        i += 2;
                        continue;
                    }
                    if c == '"' {
                        self.mode = YMode::Code;
                    }
                    i += 1;
                }
                YMode::Code | YMode::Block(_) => {
                    i += 1;
                    if c.is_whitespace() {
                        continue;
                    }
                    let prev = (i - 1).checked_sub(1).map(|p| s[p]);
                    if c == '#' && prev.is_none_or(char::is_whitespace) {
                        m.comments(&s[i - 1..]);
                        break;
                    }
                    m.code(c);
                    if start && c == '\'' {
                        self.mode = YMode::Single;
                    } else if start && c == '"' {
                        self.mode = YMode::Double;
                    } else if start && (c == '|' || c == '>') && block_header(&s[i..]) {
                        block = true;
                    }
                    start = match c {
                        '-' | ':' | '?' => next.is_none_or(char::is_whitespace),
                        '[' | '{' | ',' => true,
                        _ => false,
                    };
                }
            }
        }
        if block && self.mode == YMode::Code {
            self.mode = YMode::Block(indent);
        }
    }
}

// --- name-matched configs -------------------------------------------------------------------

/// A line is comment-only when its first non-blank character is `#`, or `;` where set.
struct LineStart {
    semicolon: bool,
}

impl Lexer for LineStart {
    fn line(&mut self, s: &[char], m: &mut Marks) {
        let Some(first) = s.iter().position(|c| !c.is_whitespace()) else {
            return;
        };
        if s[first] == '#' || (self.semicolon && s[first] == ';') {
            m.comments(s);
        } else {
            m.codes(s);
        }
    }
}

// --- SQL ------------------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Default)]
enum SqlMode {
    #[default]
    Code,
    Block(u32),
    /// A quoted string or identifier, and whether a backslash escapes in it (`E'…'`).
    Quoted(char, bool),
    /// A dollar quote closed by this tag, `$` delimiters included.
    Dollar(Vec<char>),
}

#[derive(Default)]
struct Sql {
    mode: SqlMode,
}

impl Lexer for Sql {
    fn line(&mut self, s: &[char], m: &mut Marks) {
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            let next = s.get(i + 1).copied();
            match &self.mode {
                SqlMode::Code => {
                    if c == '-' && next == Some('-') {
                        m.comments(&s[i..]);
                        break;
                    }
                    if c == '/' && next == Some('*') {
                        m.comments(&s[i..i + 2]);
                        self.mode = SqlMode::Block(1);
                        i += 2;
                        continue;
                    }
                    m.code(c);
                    let prev = i.checked_sub(1).map(|p| s[p]);
                    match c {
                        '"' => self.mode = SqlMode::Quoted(c, false),
                        '\'' => {
                            let before = i.checked_sub(2).map(|p| s[p]);
                            let escapes = matches!(prev, Some('E' | 'e')) && !is_ident(before);
                            self.mode = SqlMode::Quoted(c, escapes);
                        }
                        '$' if !is_ident(prev) && prev != Some('$') => {
                            let tag = s[i + 1..]
                                .iter()
                                .take_while(|c| c.is_alphanumeric() || **c == '_')
                                .count();
                            let digit = s.get(i + 1).is_some_and(char::is_ascii_digit);
                            if !digit && s.get(i + 1 + tag) == Some(&'$') {
                                let end = i + tag + 2;
                                m.codes(&s[i..end]);
                                self.mode = SqlMode::Dollar(s[i..end].to_vec());
                                i = end;
                                continue;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                SqlMode::Block(depth) => {
                    let depth = *depth;
                    if c == '*' && next == Some('/') {
                        m.comments(&s[i..i + 2]);
                        self.mode = if depth > 1 {
                            SqlMode::Block(depth - 1)
                        } else {
                            SqlMode::Code
                        };
                        i += 2;
                    } else if c == '/' && next == Some('*') {
                        m.comments(&s[i..i + 2]);
                        self.mode = SqlMode::Block(depth + 1);
                        i += 2;
                    } else {
                        m.comment(c);
                        i += 1;
                    }
                }
                SqlMode::Quoted(quote, escapes) => {
                    let (quote, escapes) = (*quote, *escapes);
                    m.code(c);
                    if escapes && c == '\\' {
                        if let Some(escaped) = next {
                            m.code(escaped);
                        }
                        i += 2;
                        continue;
                    }
                    if c == quote {
                        if next == Some(quote) {
                            m.code(quote);
                            i += 2;
                            continue;
                        }
                        self.mode = SqlMode::Code;
                    }
                    i += 1;
                }
                SqlMode::Dollar(tag) => {
                    if s[i..].starts_with(tag) {
                        let end = i + tag.len();
                        m.codes(&s[i..end]);
                        self.mode = SqlMode::Code;
                        i = end;
                    } else {
                        m.code(c);
                        i += 1;
                    }
                }
            }
        }
    }
}

// --- markup ---------------------------------------------------------------------------------

/// `<!-- -->` comments; in Markdown, none inside fenced and indented code blocks or code spans.
struct Markup {
    markdown: bool,
    comment: bool,
    /// The open fence's character, length and the content column of its container.
    fence: Option<(char, usize, usize)>,
    /// Whether the previous line was blank, or there was none.
    after_blank: bool,
    /// Whether the previous non-blank line was in an indented code block.
    indented: bool,
    /// The backtick run of a code span left open at the end of the previous line.
    span: Option<usize>,
    /// The content column of the list item the current lines belong to.
    list: Option<usize>,
}

impl Markup {
    fn new(markdown: bool) -> Self {
        Markup {
            markdown,
            comment: false,
            fence: None,
            after_blank: true,
            indented: false,
            span: None,
            list: None,
        }
    }

    /// Lexes `s` for comments, and in Markdown for code spans, from the current comment and
    /// code span state.
    fn inline(&mut self, s: &[char], m: &mut Marks) {
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            if let Some(run) = self.span {
                let end = closing(s, i, run).map_or(s.len(), |k| {
                    self.span = None;
                    k + run
                });
                m.codes(&s[i..end]);
                i = end;
                continue;
            }
            if self.comment {
                if holds(s, i, "-->") {
                    m.comments(&s[i..i + 3]);
                    self.comment = false;
                    i += 3;
                } else {
                    m.comment(c);
                    i += 1;
                }
                continue;
            }
            if holds(s, i, "<!--") {
                m.comments(&s[i..i + 4]);
                self.comment = true;
                i += 4;
                continue;
            }
            if self.markdown && c == '`' {
                let run = s[i..].iter().take_while(|c| **c == '`').count();
                m.codes(&s[i..i + run]);
                self.span = Some(run);
                i += run;
                continue;
            }
            m.code(c);
            i += 1;
        }
    }

    /// A Markdown line outside a comment and a fence.
    fn block(&mut self, s: &[char], m: &mut Marks) {
        let indent = indentation(s);
        if let Some(column) = list_item(s) {
            self.list = Some(column);
        } else if self.list.is_some_and(|column| indent < column) && self.after_blank {
            self.list = None;
        }
        let base = self.list.unwrap_or(0);
        let opener =
            |base: usize| fence(s, base).filter(|(c, _, rest)| *c == '~' || !rest.contains(&'`'));
        let nested = opener(base).map(|(c, run, _)| (c, run, base));
        let top = || opener(0).map(|(c, run, _)| (c, run, 0));
        // A fence opener interrupts the paragraph, and ends a code span left open in it.
        if let Some((c, run, base)) = nested.or_else(top) {
            m.codes(s);
            self.span = None;
            if base == 0 {
                self.list = None;
            }
            self.fence = Some((c, run, base));
            self.indented = false;
        } else if (self.after_blank || self.indented)
            && self.span.is_none()
            && ((base == 0 && s.first() == Some(&'\t')) || indent >= base + 4)
        {
            m.codes(s);
            self.indented = true;
        } else {
            self.indented = false;
            self.inline(s, m);
        }
    }
}

/// Where a closing run of exactly `run` backticks starts in `s`, at `from` or after it.
fn closing(s: &[char], from: usize, run: usize) -> Option<usize> {
    (from..s.len()).find(|k| {
        s[*k] == '`'
            && (*k == 0 || s[*k - 1] != '`')
            && s[*k..].iter().take_while(|c| **c == '`').count() == run
    })
}

/// The content column of a list item a line opens: after its indentation, a `-`, `*` or `+`
/// bullet, or up to nine digits and `.` or `)`, followed by spaces or the line's end.
fn list_item(s: &[char]) -> Option<usize> {
    let indent = indentation(s);
    let rest = &s[indent..];
    let marker = match rest.first()? {
        '-' | '*' | '+' => 1,
        c if c.is_ascii_digit() => {
            let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
            if digits > 9 || !matches!(rest.get(digits), Some('.' | ')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    let spaces = rest[marker..].iter().take_while(|c| **c == ' ').count();
    if spaces == 0 && marker < rest.len() {
        return None;
    }
    let spaces = if spaces == 0 || spaces > 4 { 1 } else { spaces };
    Some(indent + marker + spaces)
}

/// The fence a line opens or closes, after up to three spaces beyond the content column `base`
/// of its container: its character, length and what follows it.
fn fence(s: &[char], base: usize) -> Option<(char, usize, &[char])> {
    let indent = indentation(s);
    if indent < base || indent - base > 3 {
        return None;
    }
    let c = *s.get(indent)?;
    if c != '`' && c != '~' {
        return None;
    }
    let run = s[indent..].iter().take_while(|x| **x == c).count();
    (run >= 3).then(|| (c, run, &s[indent + run..]))
}

impl Lexer for Markup {
    fn line(&mut self, s: &[char], m: &mut Marks) {
        let blank = s.iter().all(|c| c.is_whitespace());
        if !self.markdown || self.comment {
            self.inline(s, m);
            self.after_blank = blank;
            return;
        }
        if let Some((c, run, base)) = self.fence {
            if blank || base == 0 || indentation(s) >= base {
                m.codes(s);
                if let Some((close, length, rest)) = fence(s, base)
                    && close == c
                    && length >= run
                    && rest.iter().all(|c| c.is_whitespace())
                {
                    self.fence = None;
                }
                self.after_blank = blank;
                return;
            }
            // A line less indented than the list item ends the item, and the fence with it.
            self.fence = None;
            self.list = None;
        }
        if blank {
            // A blank line ends a paragraph and its open code span, and keeps an indented code
            // block open.
            self.span = None;
        } else {
            self.block(s, m);
        }
        self.after_blank = blank;
    }
}
