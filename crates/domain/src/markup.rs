//! Markdown lexing shared by the landing floor's comment rule and the neutraliser: which
//! characters of a text are code, comment or plain text.
//!
//! The module holds two span models over one block detection:
//!
//! - [`MarkupLexer`] lexes line by line for the comment rule. In Markdown a `<!--` opens nothing
//!   inside a fenced block, an indented code block or a code span, and an unclosed code span
//!   runs on to the next lines until its closing backticks, a blank line or a fence opener, so a
//!   stray backtick makes the rest of its paragraph content.
//! - [`classify`] reads a whole text the way GitHub renders it: a backtick run is a code span
//!   only when a run of the same length closes it in the same paragraph or table cell, and is
//!   literal otherwise. Where its approximate block limits may pair backtick runs differently
//!   from GitHub, it marks the whole block group [`Class::Unsettled`].

use std::ops::Range;

/// What a character of a text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Plain text, rendered and parsed for links.
    Text,
    /// A code span with its delimiters, or a line of a fenced or indented code block.
    Code,
    /// Part of an HTML comment `<!-- -->`, delimiters included.
    Comment,
    /// Text or code span in a block group whose code spans GitHub may pair differently.
    Unsettled,
}

/// The per-line Markdown and markup lexer: `<!-- -->` comments, and in Markdown none inside
/// fenced and indented code blocks or code spans. It never gives [`Class::Unsettled`].
#[derive(Clone, Debug)]
pub struct MarkupLexer {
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

impl MarkupLexer {
    /// A lexer at the start of a text, for Markdown when `markdown` is set and for HTML-like
    /// markup, with comments only, otherwise.
    pub fn new(markdown: bool) -> Self {
        MarkupLexer {
            markdown,
            comment: false,
            fence: None,
            after_blank: true,
            indented: false,
            span: None,
            list: None,
        }
    }

    /// Lexes the next line, without its line ending, pushing one class per character of
    /// `line` onto `out`.
    pub fn line(&mut self, line: &[char], out: &mut Vec<Class>) {
        let s = line;
        let blank = s.iter().all(|c| c.is_whitespace());
        if !self.markdown || self.comment {
            self.inline(s, out);
            self.after_blank = blank;
            return;
        }
        if let Some((c, run, base)) = self.fence {
            if blank || base == 0 || indentation(s) >= base {
                push(out, Class::Code, s.len());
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
            push(out, Class::Text, s.len());
        } else {
            self.block(s, out);
        }
        self.after_blank = blank;
    }

    /// Lexes `s` for comments, and in Markdown for code spans, from the current comment and
    /// code span state.
    fn inline(&mut self, s: &[char], out: &mut Vec<Class>) {
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            if let Some(run) = self.span {
                let end = closing(s, i, run).map_or(s.len(), |k| {
                    self.span = None;
                    k + run
                });
                push(out, Class::Code, end - i);
                i = end;
                continue;
            }
            if self.comment {
                if holds(s, i, "-->") {
                    push(out, Class::Comment, 3);
                    self.comment = false;
                    i += 3;
                } else {
                    out.push(Class::Comment);
                    i += 1;
                }
                continue;
            }
            if holds(s, i, "<!--") {
                push(out, Class::Comment, 4);
                self.comment = true;
                i += 4;
                continue;
            }
            if self.markdown && c == '`' {
                let run = s[i..].iter().take_while(|c| **c == '`').count();
                push(out, Class::Code, run);
                self.span = Some(run);
                i += run;
                continue;
            }
            out.push(Class::Text);
            i += 1;
        }
    }

    /// A Markdown line outside a comment and a fence.
    fn block(&mut self, s: &[char], out: &mut Vec<Class>) {
        let indent = indentation(s);
        if let Some(column) = list_item(s) {
            self.list = Some(column);
        } else if self.list.is_some_and(|column| indent < column) && self.after_blank {
            self.list = None;
        }
        let base = self.list.unwrap_or(0);
        // A fence opener interrupts the paragraph, and ends a code span left open in it.
        if let Some((c, run, base)) = opener(s, base) {
            push(out, Class::Code, s.len());
            self.span = None;
            if base == 0 {
                self.list = None;
            }
            self.fence = Some((c, run, base));
            self.indented = false;
        } else if (self.after_blank || self.indented)
            && self.span.is_none()
            && indented_code(s, base)
        {
            push(out, Class::Code, s.len());
            self.indented = true;
        } else {
            self.indented = false;
            self.inline(s, out);
        }
    }
}

fn push(out: &mut Vec<Class>, class: Class, count: usize) {
    out.extend(std::iter::repeat_n(class, count));
}

/// The fence a line opens in a container whose content column is `base`, or failing that at
/// the top level: its character, length and the content column it belongs to. A backtick fence
/// whose info string holds a backtick opens nothing.
fn opener(s: &[char], base: usize) -> Option<(char, usize, usize)> {
    let open =
        |base: usize| fence(s, base).filter(|(c, _, rest)| *c == '~' || !rest.contains(&'`'));
    open(base)
        .map(|(c, run, _)| (c, run, base))
        .or_else(|| open(0).map(|(c, run, _)| (c, run, 0)))
}

/// Whether a line is indented as code in a container whose content column is `base`: a tab at
/// the top level, or four spaces beyond the column.
fn indented_code(s: &[char], base: usize) -> bool {
    (base == 0 && s.first() == Some(&'\t')) || indentation(s) >= base + 4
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

fn indentation(s: &[char]) -> usize {
    s.iter().take_while(|c| **c == ' ').count()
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

// --- the whole-text classifier ------------------------------------------------------------

/// What one line is to the block pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A line that is empty or whitespace only.
    Blank,
    /// A fence line or a line of an indented code block.
    Code,
    /// A line of a block group.
    Content,
}

/// One line of the text, as the block pass sees it.
struct Line {
    chars: Vec<char>,
    /// The byte offset of each character, and of the content's end last.
    offsets: Vec<usize>,
    /// The byte range of the line ending, `\r` included.
    ending: Range<usize>,
    kind: Kind,
    /// The block-quote depth.
    depth: usize,
    /// The index of the first character after the block-quote markers.
    start: usize,
    /// Whether the line is a paragraph of its own: an ATX heading, a thematic break, a setext
    /// underline or a quote line with nothing after its markers.
    own: bool,
    /// Whether the line starts a paragraph: a list item or an HTML block start.
    starts: bool,
}

impl Line {
    fn content(&self) -> &[char] {
        &self.chars[self.start..]
    }
}

/// The class of every byte of `text`, as adjacent runs of one class merged into byte ranges
/// that cover the whole text in order.
///
/// The text is lexed as Markdown by git's line model; a line's `\r` and `\n` are
/// [`Class::Text`]. Fenced and indented code lines are [`Class::Code`]. Within each paragraph
/// or GFM table cell, a backtick run is a code span only when a run of exactly its length
/// closes it there, and `<!--` opens a comment up to `-->` or the paragraph's end. Every text
/// and code span character of a block group (consecutive lines between blank lines and code
/// lines) is [`Class::Unsettled`] when a paragraph or cell in it holds an unmatched backtick
/// run, or when it holds an unescaped `|` outside a code span and no table delimiter row.
pub fn classify(text: &str) -> Vec<(Range<usize>, Class)> {
    let mut lines = split(text);
    blocks(&mut lines);
    let mut classes: Vec<Vec<Class>> = lines
        .iter()
        .map(|line| {
            let code = line.kind == Kind::Code;
            (0..line.chars.len())
                .map(|k| {
                    if code && k >= line.start {
                        Class::Code
                    } else {
                        Class::Text
                    }
                })
                .collect()
        })
        .collect();
    let mut first = 0;
    while first < lines.len() {
        if lines[first].kind != Kind::Content {
            first += 1;
            continue;
        }
        let end = (first..lines.len())
            .find(|k| lines[*k].kind != Kind::Content)
            .unwrap_or(lines.len());
        group(&lines, first..end, &mut classes);
        first = end;
    }
    ranges(text, &lines, &classes)
}

/// The lines of `text` by git's line model, with their byte offsets.
fn split(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let end = text[at..].find('\n').map_or(text.len(), |k| at + k);
        let mut content = end;
        if text[at..end].ends_with('\r') {
            content -= 1;
        }
        let mut chars = Vec::new();
        let mut offsets = Vec::new();
        for (k, c) in text[at..content].char_indices() {
            chars.push(c);
            offsets.push(at + k);
        }
        offsets.push(content);
        let next = if end < text.len() { end + 1 } else { end };
        lines.push(Line {
            chars,
            offsets,
            ending: content..next,
            kind: Kind::Content,
            depth: 0,
            start: 0,
            own: false,
            starts: false,
        });
        at = next;
    }
    lines
}

/// The block-quote depth of `s` and where its content starts after the markers.
fn quotes(s: &[char]) -> (usize, usize) {
    let mut depth = 0;
    let mut at = 0;
    loop {
        let indent = indentation(&s[at..]);
        if indent > 3 || s.get(at + indent) != Some(&'>') {
            return (depth, at);
        }
        at += indent + 1;
        if matches!(s.get(at), Some(' ' | '\t')) {
            at += 1;
        }
        depth += 1;
    }
}

/// The block pass: each line's kind, quote depth, and whether it is or starts a paragraph.
fn blocks(lines: &mut [Line]) {
    // The open fence's character, length, content column and quote depth.
    let mut open: Option<(char, usize, usize, usize)> = None;
    let mut list: Option<usize> = None;
    let mut after_blank = true;
    let mut indented = false;
    let mut paragraph = false;
    for line in lines.iter_mut() {
        let (depth, start) = quotes(&line.chars);
        line.depth = depth;
        line.start = start;
        let s = &line.chars[start..];
        let blank = s.iter().all(|c| c.is_whitespace());
        if let Some((c, run, base, inside)) = open {
            if depth >= inside && (blank || base == 0 || indentation(s) >= base) {
                line.kind = Kind::Code;
                if let Some((close, length, rest)) = fence(s, base)
                    && close == c
                    && length >= run
                    && rest.iter().all(|c| c.is_whitespace())
                {
                    open = None;
                }
                after_blank = blank;
                paragraph = false;
                continue;
            }
            open = None;
            list = None;
        }
        if blank {
            line.kind = if line.chars.iter().all(|c| c.is_whitespace()) {
                Kind::Blank
            } else {
                line.own = true;
                Kind::Content
            };
            after_blank = true;
            paragraph = false;
            continue;
        }
        let indent = indentation(s);
        let item = list_item(s);
        if let Some(column) = item {
            list = Some(column);
        } else if list.is_some_and(|column| indent < column) && after_blank {
            list = None;
        }
        let base = list.unwrap_or(0);
        if let Some((c, run, base)) = opener(s, base) {
            line.kind = Kind::Code;
            if base == 0 {
                list = None;
            }
            open = Some((c, run, base, depth));
            indented = false;
            paragraph = false;
        } else if (!paragraph || indented) && indented_code(s, base) {
            line.kind = Kind::Code;
            indented = true;
            paragraph = false;
        } else {
            line.kind = Kind::Content;
            indented = false;
            line.own = heading(s) || thematic(s) || underline(s);
            line.starts = !line.own && (html_start(s) || item.is_some_and(|_| interrupts(s)));
            paragraph = !line.own;
        }
        after_blank = false;
    }
}

/// Whether a list item may interrupt a paragraph: a bullet, or an ordered marker numbered 1.
/// Elsewhere every list item starts a paragraph anyway.
fn interrupts(s: &[char]) -> bool {
    let rest = &s[indentation(s)..];
    match rest.first() {
        Some(c) if c.is_ascii_digit() => {
            let digits: String = rest.iter().take_while(|c| c.is_ascii_digit()).collect();
            digits.trim_start_matches('0') == "1"
        }
        _ => true,
    }
}

/// What follows the indentation of `s`, when it is at most three spaces.
fn leading(s: &[char]) -> Option<&[char]> {
    let indent = indentation(s);
    (indent <= 3).then(|| &s[indent..])
}

/// An ATX heading: one to six `#`, then a space, a tab or the end.
fn heading(s: &[char]) -> bool {
    leading(s).is_some_and(|rest| {
        let hashes = rest.iter().take_while(|c| **c == '#').count();
        (1..=6).contains(&hashes) && rest.get(hashes).is_none_or(|c| *c == ' ' || *c == '\t')
    })
}

/// A thematic break: three or more of one of `-`, `*` and `_`, with optional spaces.
fn thematic(s: &[char]) -> bool {
    leading(s).is_some_and(|rest| {
        let Some(&mark) = rest.first() else {
            return false;
        };
        matches!(mark, '-' | '*' | '_')
            && rest.iter().all(|c| *c == mark || *c == ' ' || *c == '\t')
            && rest.iter().filter(|c| **c == mark).count() >= 3
    })
}

/// A setext underline of `=`, with optional trailing spaces.
fn underline(s: &[char]) -> bool {
    leading(s).is_some_and(|rest| {
        let marks = rest.iter().take_while(|c| **c == '=').count();
        marks > 0 && rest[marks..].iter().all(|c| c.is_whitespace())
    })
}

/// An HTML block start: `<` and `/`, `!` or `?`, or `<` and a tag name of ASCII letters,
/// digits and `-` ended by whitespace, `>`, `/` or the line's end (so an autolink starts none).
fn html_start(s: &[char]) -> bool {
    leading(s).is_some_and(|rest| {
        if rest.first() != Some(&'<') {
            return false;
        }
        match rest.get(1) {
            Some('/' | '!' | '?') => true,
            Some(c) if c.is_ascii_alphabetic() => {
                let name = rest[1..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == '-')
                    .count();
                rest.get(1 + name)
                    .is_none_or(|c| c.is_whitespace() || matches!(c, '>' | '/'))
            }
            _ => false,
        }
    })
}

/// The positions of the unescaped `|` in `s`.
fn pipes(s: &[char]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            '\\' => i += 1,
            '|' => found.push(i),
            _ => {}
        }
        i += 1;
    }
    found
}

/// Whether `s` is a table delimiter row: cells of optional spaces, an optional `:`, one or more
/// `-`, an optional `:` and optional spaces, split at unescaped `|`, with at least one `|`.
fn delimiter_row(s: &[char]) -> bool {
    let Some(rest) = leading(s) else {
        return false;
    };
    let bars = pipes(rest);
    if bars.is_empty() {
        return false;
    }
    let mut cells: Vec<&[char]> = Vec::new();
    let mut from = 0;
    for bar in bars.iter().chain(std::iter::once(&rest.len())) {
        cells.push(&rest[from..*bar]);
        from = bar + 1;
    }
    let blank = |cell: &&[char]| cell.iter().all(|c| c.is_whitespace());
    if cells.first().is_some_and(blank) {
        cells.remove(0);
    }
    if cells.last().is_some_and(blank) {
        cells.pop();
    }
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell: String = cell.iter().collect();
            let cell = cell.trim();
            let cell = cell.strip_prefix(':').unwrap_or(cell);
            let cell = cell.strip_suffix(':').unwrap_or(cell);
            !cell.is_empty() && cell.chars().all(|c| c == '-')
        })
}

/// Whether `s` starts, after up to three spaces, with `|`.
fn leading_pipe(s: &[char]) -> bool {
    leading(s).is_some_and(|rest| rest.first() == Some(&'|'))
}

/// What resolving one paragraph or cell found.
#[derive(Default)]
struct Found {
    /// A backtick run no run of its length closes.
    unmatched: bool,
    /// An unescaped `|` outside a code span and a comment.
    pipe: bool,
}

/// A piece of a paragraph or cell: a line and a character range in it.
type Piece = (usize, Range<usize>);

/// Classifies one block group's lines, the line range `group` of `lines`.
fn group(lines: &[Line], group: Range<usize>, classes: &mut [Vec<Class>]) {
    let content = |k: usize| lines[k].content();
    // The table rows: from each header, through its delimiter row, to the table's end.
    let mut table = vec![false; lines.len()];
    let mut delimiter = false;
    for k in group.start + 1..group.end {
        let header = k - 1;
        let row = |j: usize| !lines[j].own && !lines[j].starts && lines[j].depth == lines[k].depth;
        if table[k] || table[header] || !row(header) || !delimiter_row(content(k)) {
            continue;
        }
        delimiter = true;
        table[header] = true;
        let end = (k + 1..group.end).find(|j| !row(*j)).unwrap_or(group.end);
        table[k..end].fill(true);
    }
    let mut found = Found::default();
    let mut paragraph: Vec<Piece> = Vec::new();
    for k in group.clone() {
        let line = &lines[k];
        let cells = table[k] || line.own || leading_pipe(content(k));
        let breaks = cells
            || line.starts
            || paragraph
                .last()
                .is_some_and(|(prev, _)| lines[*prev].depth != line.depth || table[*prev]);
        if breaks {
            resolve(lines, &paragraph, classes, &mut found);
            paragraph.clear();
        }
        if cells {
            let s = content(k);
            let bars = pipes(s);
            found.pipe |= !delimiter && !bars.is_empty();
            let mut from = 0;
            for bar in bars.iter().chain(std::iter::once(&s.len())) {
                let piece = (k, line.start + from..line.start + bar);
                resolve(lines, &[piece], classes, &mut found);
                from = bar + 1;
            }
        } else {
            paragraph.push((k, line.start..line.chars.len()));
        }
    }
    resolve(lines, &paragraph, classes, &mut found);
    if found.unmatched || (found.pipe && !delimiter) {
        for k in group {
            for class in classes[k].iter_mut() {
                if matches!(class, Class::Text | Class::Code) {
                    *class = Class::Unsettled;
                }
            }
        }
    }
}

/// Resolves the code spans and comments of one paragraph or cell, made of `pieces`, joined by
/// line breaks.
fn resolve(lines: &[Line], pieces: &[Piece], classes: &mut [Vec<Class>], found: &mut Found) {
    // Each character with its line and index, and a line break between pieces.
    let mut seq: Vec<(char, Option<(usize, usize)>)> = Vec::new();
    for (n, (k, range)) in pieces.iter().enumerate() {
        if n > 0 {
            seq.push(('\n', None));
        }
        seq.extend(range.clone().map(|i| (lines[*k].chars[i], Some((*k, i)))));
    }
    let mut mark = |from: usize, to: usize, class: Class| {
        for (_, at) in &seq[from..to] {
            if let Some((k, i)) = at {
                classes[*k][*i] = class;
            }
        }
    };
    let at = |i: usize| seq.get(i).map(|(c, _)| *c);
    let run_at = |i: usize| (i..seq.len()).take_while(|k| seq[*k].0 == '`').count();
    let mut i = 0;
    while i < seq.len() {
        let c = seq[i].0;
        if c == '\\' && at(i + 1).is_some_and(|n| n.is_ascii_punctuation()) {
            i += 2;
            continue;
        }
        if c == '<' && at(i + 1) == Some('!') && at(i + 2) == Some('-') && at(i + 3) == Some('-') {
            let end = (i + 4..seq.len())
                .find(|k| at(*k) == Some('-') && at(k + 1) == Some('-') && at(k + 2) == Some('>'))
                .map_or(seq.len(), |k| k + 3);
            mark(i, end, Class::Comment);
            i = end;
            continue;
        }
        if c == '`' {
            let run = run_at(i);
            let close = (i + run..seq.len())
                .find(|k| seq[*k].0 == '`' && seq[*k - 1].0 != '`' && run_at(*k) == run);
            match close {
                Some(k) => {
                    mark(i, k + run, Class::Code);
                    i = k + run;
                }
                None => {
                    found.unmatched = true;
                    i += run;
                }
            }
            continue;
        }
        if c == '|' {
            found.pipe = true;
        }
        i += 1;
    }
}

/// The classes as merged byte ranges over the whole text.
fn ranges(text: &str, lines: &[Line], classes: &[Vec<Class>]) -> Vec<(Range<usize>, Class)> {
    let mut out: Vec<(Range<usize>, Class)> = Vec::new();
    let mut add = |range: Range<usize>, class: Class| {
        if range.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((last, was)) if *was == class && last.end == range.start => last.end = range.end,
            _ => out.push((range, class)),
        }
    };
    for (line, classes) in lines.iter().zip(classes) {
        for (k, class) in classes.iter().enumerate() {
            add(line.offsets[k]..line.offsets[k + 1], *class);
        }
        add(line.ending.clone(), Class::Text);
    }
    debug_assert_eq!(out.last().map_or(0, |(range, _)| range.end), text.len());
    out
}
