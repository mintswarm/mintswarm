//! The sign-off scan: which configured sign-off lines a text shows on a line of their own, and
//! whether the owner of a description or comment added the line themself, by design §9.3.
//!
//! The text, read with CRLF as LF, is parsed as CommonMark with GitHub's extensions, so the
//! parser decides blocks, fences, indentation, list items, link reference definitions and what is
//! raw HTML. A candidate is one line:
//!
//! - a line of a paragraph's or tight list item's inline content, split at soft and hard breaks,
//!   made of plain text alone;
//! - a line of a fenced code block whose info word is not a diagram (`mermaid`, `geojson`,
//!   `topojson`, `stl`).
//!
//! Lines in a block quote, a heading, a table cell or indented code are never candidates, and
//! neither is a line holding any other inline markup. Every piece of raw HTML is fed, in document
//! order, to a small HTML tokenizer ([`HtmlTokenizer`]), and a candidate counts only while the
//! tokenizer is in its data state, so a line after an unclosed comment, tag, quoted attribute or
//! raw-text element never counts. The rendered text between raw HTML is not fed: it only escapes
//! `<`, `>`, `&` and `"`, so leaving it out can keep a state open longer than a browser would,
//! never close one early. Every approximation here only rejects.

use mintswarm_config::{Cla, ClaVersion};
use mintswarm_domain::cla::EditHistory;
use mintswarm_domain::tracker::Login;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// The fence info words GitHub renders as diagrams or maps, whose lines never show as text.
const DIAGRAMS: [&str; 4] = ["mermaid", "geojson", "topojson", "stl"];

/// The elements whose content the HTML tokenizer reads as raw text, up to their end tag.
const RAW_TEXT: [&str; 10] = [
    "script",
    "style",
    "textarea",
    "title",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "noscript",
    "plaintext",
];

/// The configured versions whose sign-off line `text` shows on a line of its own, oldest first.
pub fn signed_versions<'c>(text: &str, cla: &'c Cla) -> Vec<&'c ClaVersion> {
    let text = text.replace("\r\n", "\n");
    let mut scan = Scan::new(cla);
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    for event in Parser::new_ext(&text, options) {
        scan.event(event);
    }
    scan.flush();
    cla.versions()
        .iter()
        .zip(scan.found)
        .filter_map(|(version, found)| found.then_some(version))
        .collect()
}

/// Whether `text` shows `version`'s sign-off line on a line of its own.
pub fn holds(text: &str, cla: &Cla, version: &str) -> bool {
    signed_versions(text, cla)
        .iter()
        .any(|signed| signed.version() == version)
}

/// The login of the editor who added `version`'s line to a text `owner` owns, when the text
/// counts as `owner`'s signature; `None` when it does not.
///
/// - `current`, the text as served, must hold the line.
/// - A text never edited (no revisions, no last editor) is the owner's.
/// - The history is partial when it is not `complete`, when it lacks the created revision while
///   revisions exist, or when any revision is deleted or has no text. Then the text counts only
///   when its last editor is absent or is the owner, and the editor is the owner.
/// - In a full history, the earliest revision that holds the line decides: the created revision
///   is the owner's, and a later one counts only when the owner made it.
///
/// Logins compare ignoring ASCII case.
pub fn added_by_owner(
    current: &str,
    history: &EditHistory,
    owner: &Login,
    cla: &Cla,
    version: &str,
) -> Option<Login> {
    if !holds(current, cla, version) {
        return None;
    }
    let is_owner = |login: &Login| login.0.eq_ignore_ascii_case(&owner.0);
    if history.edits.is_empty() && history.last_edited_by.is_none() {
        return Some(owner.clone());
    }
    let partial = !history.complete
        || (!history.includes_created_edit && !history.edits.is_empty())
        || history
            .edits
            .iter()
            .any(|edit| edit.deleted || edit.text.is_none());
    if partial {
        return match &history.last_edited_by {
            None => Some(owner.clone()),
            Some(editor) if is_owner(editor) => Some(owner.clone()),
            Some(_) => None,
        };
    }
    let (index, edit) = history.edits.iter().enumerate().find(|(_, edit)| {
        edit.text
            .as_deref()
            .is_some_and(|text| holds(text, cla, version))
    })?;
    if index == 0 {
        return Some(owner.clone());
    }
    edit.editor
        .as_ref()
        .filter(|editor| is_owner(editor))
        .cloned()
}

/// When a text was last edited, or created when it never was: the signature's `edited_at`.
pub fn edited_at(history: &EditHistory) -> &str {
    history
        .last_edited_at
        .as_deref()
        .unwrap_or(&history.created_at)
}

/// A block the scan is inside.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Block {
    /// A paragraph, whose inline content gives candidates.
    Paragraph,
    /// A list item, whose inline content in a tight list gives candidates.
    Item,
    /// A block quote, inside which nothing is a candidate.
    Quote,
    /// Any other block.
    Other,
}

/// The line of inline content being read.
struct Line {
    text: String,
    /// Whether it holds plain text alone.
    clean: bool,
}

/// The fenced code block being read.
struct Code {
    text: String,
    /// Whether its lines are candidates: a non-diagram fence, outside quotes, in the data state.
    counts: bool,
}

/// One pass over the parser's events.
struct Scan<'c> {
    cla: &'c Cla,
    found: Vec<bool>,
    html: HtmlTokenizer,
    blocks: Vec<Block>,
    inline_depth: usize,
    line: Option<Line>,
    code: Option<Code>,
}

impl<'c> Scan<'c> {
    fn new(cla: &'c Cla) -> Self {
        Self {
            cla,
            found: vec![false; cla.versions().len()],
            html: HtmlTokenizer::new(),
            blocks: Vec::new(),
            inline_depth: 0,
            line: None,
            code: None,
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text),
            Event::InlineHtml(html) => {
                self.dirty();
                self.html.feed(&html);
            }
            Event::Html(html) => {
                self.flush();
                self.html.feed(&html);
            }
            Event::SoftBreak | Event::HardBreak | Event::Rule => self.flush(),
            Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::FootnoteReference(_)
            | Event::TaskListMarker(_) => self.dirty(),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Emphasis
            | Tag::Strong
            | Tag::Strikethrough
            | Tag::Superscript
            | Tag::Subscript
            | Tag::Link { .. }
            | Tag::Image { .. } => {
                self.dirty();
                self.inline_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let fenced = match kind {
                    CodeBlockKind::Fenced(info) => {
                        let word = info.split_whitespace().next().unwrap_or("");
                        !DIAGRAMS
                            .iter()
                            .any(|diagram| diagram.eq_ignore_ascii_case(word))
                    }
                    CodeBlockKind::Indented => false,
                };
                let counts = fenced && !self.quoted() && self.html.in_data();
                self.code = Some(Code {
                    text: String::new(),
                    counts,
                });
                self.blocks.push(Block::Other);
            }
            Tag::Paragraph => self.open(Block::Paragraph),
            Tag::Item => self.open(Block::Item),
            Tag::BlockQuote(_) => self.open(Block::Quote),
            Tag::Heading { .. }
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Table(_)
            | Tag::TableHead
            | Tag::TableRow
            | Tag::TableCell
            | Tag::MetadataBlock(_) => self.open(Block::Other),
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::Link
            | TagEnd::Image => {
                self.dirty();
                self.inline_depth = self.inline_depth.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take()
                    && code.counts
                {
                    for line in code.text.split('\n') {
                        self.candidate(line);
                    }
                }
                self.blocks.pop();
            }
            _ => {
                self.flush();
                self.blocks.pop();
            }
        }
    }

    fn open(&mut self, block: Block) {
        self.flush();
        self.blocks.push(block);
    }

    fn text(&mut self, text: &str) {
        if let Some(code) = &mut self.code {
            code.text.push_str(text);
            return;
        }
        if let Some(line) = &mut self.line {
            line.text.push_str(text);
        } else if self.inline_context() {
            self.line = Some(Line {
                text: text.to_owned(),
                clean: self.inline_depth == 0,
            });
        }
    }

    /// Mark the current line as holding more than plain text.
    fn dirty(&mut self) {
        if let Some(line) = &mut self.line {
            line.clean = false;
        } else if self.inline_context() {
            self.line = Some(Line {
                text: String::new(),
                clean: false,
            });
        }
    }

    /// End the current line, counting it when it is a candidate.
    fn flush(&mut self) {
        if let Some(line) = self.line.take()
            && line.clean
        {
            self.candidate(&line.text);
        }
    }

    /// Count `line` when it is a sign-off line and no raw HTML hides it.
    fn candidate(&mut self, line: &str) {
        if !self.html.in_data() {
            return;
        }
        let line = line.trim();
        for (found, version) in self.found.iter_mut().zip(self.cla.versions()) {
            if version.line() == line {
                *found = true;
            }
        }
    }

    /// Whether inline content here gives candidates: directly in a paragraph or list item, and
    /// outside every block quote.
    fn inline_context(&self) -> bool {
        matches!(self.blocks.last(), Some(Block::Paragraph | Block::Item)) && !self.quoted()
    }

    fn quoted(&self) -> bool {
        self.blocks.contains(&Block::Quote)
    }
}

/// The state of an [`HtmlTokenizer`].
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    /// Text.
    Data,
    /// After `<`.
    TagOpen,
    /// After `</`.
    EndTagOpen,
    /// After `<!`, with the dashes read since (none or one).
    Declaration { dashes: u8 },
    /// Inside a tag.
    Tag {
        /// The tag name read so far, lower-cased.
        name: String,
        /// Whether the name is still being read.
        naming: bool,
        /// Whether it is an end tag.
        end: bool,
        /// The quote of the attribute value being read.
        quote: Option<char>,
    },
    /// Inside `<!-- … -->`, with the dashes read just before.
    Comment { dashes: u8 },
    /// Inside `<!…>` or `<?…>`.
    BogusComment,
    /// Inside a raw-text element, with how many characters of its end tag `</name` were read.
    RawText {
        /// The element's name.
        name: &'static str,
        /// The characters of `</name` read.
        matched: usize,
        /// For `script`: inside `<!-- … -->`, where its end tag is not read.
        escaped: bool,
        /// The dashes read just before, up to two, for `-->`.
        dashes: u8,
        /// The characters of `<!--` read.
        opening: usize,
    },
    /// After `</name` in a raw-text element.
    RawTextEnd { name: &'static str },
    /// Inside `<plaintext>`, which never ends.
    Plaintext,
}

/// A small HTML tokenizer over the raw HTML of a text, fed piece by piece in document order. It
/// follows a browser's tokenizer where that decides what shows, and errs towards staying out of
/// the data state:
///
/// - a `<` opens a tag only before a letter, `/`, `!` or `?`;
/// - a quote in a tag opens a value, in which `>` does not end the tag;
/// - a comment runs from `<!--` to `-->`, read strictly, so `<!-->` does not close it;
/// - `<!…>` (other than `<!--`) and `<?…>` are bogus comments, up to `>`;
/// - `script`, `style`, `textarea`, `title`, `xmp`, `iframe`, `noembed`, `noframes` and
///   `noscript` hold raw text up to their end tag, and `plaintext` never ends; inside `script`,
///   an end tag between `<!--` and `-->` does not end it.
#[derive(Clone, Debug)]
pub struct HtmlTokenizer {
    state: State,
}

impl Default for HtmlTokenizer {
    fn default() -> Self {
        Self::new()
    }
}

impl HtmlTokenizer {
    /// A tokenizer in its data state.
    pub fn new() -> Self {
        Self { state: State::Data }
    }

    /// Whether the tokenizer is in its data state, where text shows.
    pub fn in_data(&self) -> bool {
        self.state == State::Data
    }

    /// Read `html`, continuing from the state the earlier pieces left.
    pub fn feed(&mut self, html: &str) {
        for c in html.chars() {
            self.step(c);
        }
    }

    fn step(&mut self, c: char) {
        let state = std::mem::replace(&mut self.state, State::Data);
        self.state = match state {
            State::Data => data(c),
            State::TagOpen => match c {
                c if c.is_ascii_alphabetic() => tag(c, false),
                '/' => State::EndTagOpen,
                '!' => State::Declaration { dashes: 0 },
                '?' => State::BogusComment,
                c => data(c),
            },
            State::EndTagOpen => match c {
                c if c.is_ascii_alphabetic() => tag(c, true),
                '>' => State::Data,
                _ => State::BogusComment,
            },
            State::Declaration { dashes } => match (c, dashes) {
                ('-', 0) => State::Declaration { dashes: 1 },
                ('-', _) => State::Comment { dashes: 0 },
                ('>', _) => State::Data,
                _ => State::BogusComment,
            },
            State::Comment { dashes } => match c {
                '-' => State::Comment {
                    dashes: dashes.saturating_add(1).min(2),
                },
                '>' if dashes >= 2 => State::Data,
                _ => State::Comment { dashes: 0 },
            },
            State::BogusComment => match c {
                '>' => State::Data,
                _ => State::BogusComment,
            },
            State::Tag {
                name,
                naming,
                end,
                quote,
            } => in_tag(c, name, naming, end, quote),
            State::RawText {
                name,
                matched,
                escaped,
                dashes,
                opening,
            } => raw_text(c, name, matched, escaped, dashes, opening),
            State::RawTextEnd { name } => match c {
                '>' => State::Data,
                c if c.is_ascii_whitespace() || c == '/' => State::Tag {
                    name: name.to_owned(),
                    naming: false,
                    end: true,
                    quote: None,
                },
                c => raw_text(c, name, 0, false, 0, 0),
            },
            State::Plaintext => State::Plaintext,
        };
    }
}

fn data(c: char) -> State {
    if c == '<' {
        State::TagOpen
    } else {
        State::Data
    }
}

fn tag(first: char, end: bool) -> State {
    State::Tag {
        name: first.to_ascii_lowercase().to_string(),
        naming: true,
        end,
        quote: None,
    }
}

fn in_tag(c: char, mut name: String, naming: bool, end: bool, quote: Option<char>) -> State {
    if let Some(open) = quote {
        let quote = (c != open).then_some(open);
        return State::Tag {
            name,
            naming,
            end,
            quote,
        };
    }
    match c {
        '"' | '\'' => State::Tag {
            name,
            naming: false,
            end,
            quote: Some(c),
        },
        '>' => {
            if end {
                return State::Data;
            }
            match RAW_TEXT.iter().find(|raw| **raw == name) {
                Some(&"plaintext") => State::Plaintext,
                Some(raw) => State::RawText {
                    name: raw,
                    matched: 0,
                    escaped: false,
                    dashes: 0,
                    opening: 0,
                },
                None => State::Data,
            }
        }
        c if naming && !c.is_ascii_whitespace() && c != '/' => {
            name.push(c.to_ascii_lowercase());
            State::Tag {
                name,
                naming: true,
                end,
                quote: None,
            }
        }
        _ => State::Tag {
            name,
            naming: false,
            end,
            quote: None,
        },
    }
}

/// One character of a raw-text element's content. Inside `script`, `<!--` opens an escaped run
/// that only `-->` closes, read strictly, and the end tag does not end the element inside it.
fn raw_text(
    c: char,
    name: &'static str,
    matched: usize,
    escaped: bool,
    dashes: u8,
    opening: usize,
) -> State {
    let lower = c.to_ascii_lowercase();
    let script = name == "script";
    let mut escaped = escaped && !(lower == '>' && dashes >= 2);
    let mut dashes = if lower == '-' {
        dashes.saturating_add(1).min(2)
    } else {
        0
    };
    let opening = match (opening, lower) {
        (_, '<') => 1,
        (1, '!') => 2,
        (2, '-') => 3,
        (3, '-') => 4,
        _ => 0,
    };
    if script && opening == 4 {
        escaped = true;
        dashes = 0;
    }
    let escaped = script && escaped;
    let expected = match matched {
        0 => Some('<'),
        1 => Some('/'),
        at => name.chars().nth(at - 2),
    };
    let matched = if expected == Some(lower) {
        matched + 1
    } else if lower == '<' {
        1
    } else {
        0
    };
    if matched == name.len() + 2 {
        if !escaped {
            return State::RawTextEnd { name };
        }
        return State::RawText {
            name,
            matched: 0,
            escaped,
            dashes,
            opening,
        };
    }
    State::RawText {
        name,
        matched,
        escaped,
        dashes,
        opening,
    }
}
