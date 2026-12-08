//! The sign-off scan: which configured sign-off lines a text shows on a line of their own, and
//! whether the owner of a description or comment added the line themself, by design §9.3.
//!
//! The text, read with CRLF as LF, is parsed as CommonMark with GitHub's extensions, so the
//! parser decides blocks, fences, indentation, list items, link reference definitions and what is
//! raw HTML. A candidate is one line:
//!
//! - a line of a paragraph's or tight list item's inline content, split at soft and hard breaks,
//!   made of plain text alone, unless the whole content opens with `$$` and closes with a second
//!   `$$`, on one line or across several, which GitHub renders as display math; a `$$` elsewhere,
//!   or content with text or other inline markup before the opener or after the closer, hides
//!   nothing;
//! - a line of a fenced code block whose info word is not a diagram or math (`mermaid`,
//!   `geojson`, `topojson`, `stl`, `math`), matched as written, in lowercase.
//!
//! Lines in a block quote, a heading, a table cell or indented code are never candidates, and
//! neither is a line holding any other inline markup.
//!
//! Every piece of raw HTML, each inline HTML event and each HTML block, is fed in document order
//! to a small HTML tokenizer ([`HtmlTokenizer`]) that follows a browser's tokenizer. The text
//! GitHub renders between those pieces is not fed, and the markup it generates there (quoted
//! `href`, `lang` and `type` attributes among it) would move a browser's state where the
//! tokenizer's does not follow. So the scan fails closed: once a piece of raw HTML ends with the
//! tokenizer outside its data state, inside a tag, an attribute value or a comment, no later
//! candidate of the text counts.
//!
//! GitHub's tag filter escapes `script`, `style`, `textarea`, `title`, `xmp`, `iframe`,
//! `noembed`, `noframes` and `plaintext`, and its sanitiser drops a `noscript` tag but keeps its
//! content, so the tokenizer reads all of them as ordinary tags.

use mintswarm_config::{Cla, ClaVersion};
use mintswarm_domain::cla::EditHistory;
use mintswarm_domain::tracker::Login;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// The fence info words GitHub renders as diagrams, maps or math, whose lines never show as
/// text. A fence's info word is matched as written: GitHub shows `GeoJSON` or `Mermaid` as code.
const DIAGRAMS: [&str; 5] = ["mermaid", "geojson", "topojson", "stl", "math"];

/// The display-math delimiter GitHub renders the content between as LaTeX.
const DISPLAY_MATH: &str = "$$";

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
    scan.settle();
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
///   when its last editor is the owner and no revision present that holds the line names another
///   editor; the editor is the owner. An edited text whose last editor is unknown never counts.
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
        let other_added = history.edits.iter().any(|edit| {
            edit.editor.as_ref().is_some_and(|editor| !is_owner(editor))
                && edit
                    .text
                    .as_deref()
                    .is_some_and(|text| holds(text, cla, version))
        });
        return match &history.last_edited_by {
            Some(editor) if is_owner(editor) && !other_added => Some(owner.clone()),
            _ => None,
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
    /// An HTML block, whose raw HTML is checked once it ends.
    Html,
    /// Any other block.
    Other,
}

/// A line of inline content.
struct Line {
    text: String,
    /// Whether it holds plain text alone.
    clean: bool,
    /// Whether content other than text, such as a code span or inline HTML, comes before its
    /// first text.
    lead: bool,
    /// Whether content other than text comes after its last text.
    trail: bool,
}

/// The fenced code block being read.
struct Code {
    text: String,
    /// Whether its lines are candidates: a non-diagram fence, outside quotes, before any hiding
    /// raw HTML.
    counts: bool,
}

/// One pass over the parser's events.
struct Scan<'c> {
    cla: &'c Cla,
    found: Vec<bool>,
    html: HtmlTokenizer,
    /// Set once a piece of raw HTML ended outside the data state; no later line counts.
    hidden: bool,
    blocks: Vec<Block>,
    inline_depth: usize,
    /// The line being read.
    line: Option<Line>,
    /// The lines of the current inline content read so far, each with whether it is a candidate.
    lines: Vec<(Line, bool)>,
    code: Option<Code>,
}

impl<'c> Scan<'c> {
    fn new(cla: &'c Cla) -> Self {
        Self {
            cla,
            found: vec![false; cla.versions().len()],
            html: HtmlTokenizer::new(),
            hidden: false,
            blocks: Vec::new(),
            inline_depth: 0,
            line: None,
            lines: Vec::new(),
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
                self.latch();
            }
            Event::Html(html) => {
                self.settle();
                self.html.feed(&html);
                if !self.blocks.contains(&Block::Html) {
                    self.latch();
                }
            }
            Event::SoftBreak | Event::HardBreak => self.flush(),
            Event::Rule => self.settle(),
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
                self.settle();
                let fenced = match kind {
                    CodeBlockKind::Fenced(info) => {
                        let word = info.split_whitespace().next().unwrap_or("");
                        !DIAGRAMS.contains(&word)
                    }
                    CodeBlockKind::Indented => false,
                };
                let counts = fenced && !self.quoted() && self.visible();
                self.code = Some(Code {
                    text: String::new(),
                    counts,
                });
                self.blocks.push(Block::Other);
            }
            Tag::Paragraph => self.open(Block::Paragraph),
            Tag::Item => self.open(Block::Item),
            Tag::BlockQuote(_) => self.open(Block::Quote),
            Tag::HtmlBlock => self.open(Block::Html),
            Tag::Heading { .. }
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
                        self.matches(line);
                    }
                }
                self.blocks.pop();
            }
            TagEnd::HtmlBlock => {
                self.settle();
                self.blocks.pop();
                self.latch();
            }
            _ => {
                self.settle();
                self.blocks.pop();
            }
        }
    }

    fn open(&mut self, block: Block) {
        self.settle();
        self.blocks.push(block);
    }

    fn text(&mut self, text: &str) {
        if let Some(code) = &mut self.code {
            code.text.push_str(text);
            return;
        }
        if let Some(line) = &mut self.line {
            line.text.push_str(text);
            line.trail = false;
        } else if self.inline_context() {
            self.line = Some(Line {
                text: text.to_owned(),
                clean: self.inline_depth == 0,
                lead: false,
                trail: false,
            });
        }
    }

    /// Mark the current line as holding more than plain text.
    fn dirty(&mut self) {
        if let Some(line) = &mut self.line {
            line.clean = false;
            if line.text.is_empty() {
                line.lead = true;
            } else {
                line.trail = true;
            }
        } else if self.inline_context() {
            self.line = Some(Line {
                text: String::new(),
                clean: false,
                lead: true,
                trail: false,
            });
        }
    }

    /// End the current line, noting whether it is a candidate where it stands.
    fn flush(&mut self) {
        if let Some(line) = self.line.take() {
            let candidate = line.clean && self.visible();
            self.lines.push((line, candidate));
        }
    }

    /// End the current inline content, counting its candidate lines unless the whole content is
    /// display math: its first line, trimmed at the start, opens with `$$` and its last line,
    /// trimmed at the end, closes with a second `$$`. On one line the opener and the closer are
    /// distinct marks, so a lone `$$` hides nothing, and neither does a `$$` with content before
    /// the opener or after the closer, plain text or other inline markup alike.
    fn settle(&mut self) {
        self.flush();
        let lines = std::mem::take(&mut self.lines);
        if display_math(&lines) {
            return;
        }
        for (line, candidate) in lines {
            if candidate {
                self.matches(&line.text);
            }
        }
    }

    /// Note every configured version whose sign-off line `line` is, once trimmed.
    fn matches(&mut self, line: &str) {
        let line = line.trim();
        for (found, version) in self.found.iter_mut().zip(self.cla.versions()) {
            if version.line() == line {
                *found = true;
            }
        }
    }

    /// Whether text here can show: no earlier raw HTML hid what follows it.
    fn visible(&self) -> bool {
        !self.hidden && self.html.in_data()
    }

    /// Hide every later line when the raw HTML read so far left the data state.
    fn latch(&mut self) {
        if !self.html.in_data() {
            self.hidden = true;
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

/// Whether `lines`, the lines of one inline content, are display math as a whole.
fn display_math(lines: &[(Line, bool)]) -> bool {
    let (Some((first, _)), Some((last, _))) = (lines.first(), lines.last()) else {
        return false;
    };
    let opens = !first.lead && first.text.trim_start().starts_with(DISPLAY_MATH);
    let closes = !last.trail && last.text.trim_end().ends_with(DISPLAY_MATH);
    let apart = lines.len() > 1 || first.text.trim().len() >= 2 * DISPLAY_MATH.len();
    opens && closes && apart
}

/// The state of an [`HtmlTokenizer`], named after the browser tokenizer's states it follows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Data,
    TagOpen,
    EndTagOpen,
    TagName,
    BeforeAttributeName,
    AttributeName,
    AfterAttributeName,
    BeforeAttributeValue,
    /// Inside a value opened by the quote it holds.
    AttributeValueQuoted(char),
    AttributeValueUnquoted,
    AfterAttributeValueQuoted,
    SelfClosingStartTag,
    /// After `<!`, with the dashes read since (none or one).
    MarkupDeclarationOpen(u8),
    CommentStart,
    CommentStartDash,
    Comment,
    CommentEndDash,
    CommentEnd,
    CommentEndBang,
    BogusComment,
}

/// A small HTML tokenizer over the raw HTML of a text, fed piece by piece in document order. It
/// follows the browser tokenizer's states for tags, attributes (a quote opens a value only after
/// `=`), comments (`<!-->`, `<!--->` and `--!>` close one), bogus comments (`<!…>` other than
/// `<!--`, `<?…>`, and `</` before a non-letter, up to `>`). The elements GitHub's tag filter
/// escapes, and the `noscript` tag its sanitiser drops, are ordinary tags here.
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
            let mut state = std::mem::replace(&mut self.state, State::Data);
            // A state that hands the character on to the next one returns `Err`.
            loop {
                match step(state, c) {
                    Ok(next) => {
                        state = next;
                        break;
                    }
                    Err(next) => state = next,
                }
            }
            self.state = state;
        }
    }
}

/// The state after `c` in `state`: `Ok` once `c` is consumed, `Err` with the state that reads
/// `c` again.
fn step(state: State, c: char) -> Result<State, State> {
    let space = matches!(c, '\t' | '\n' | '\x0c' | ' ');
    Ok(match state {
        State::Data => match c {
            '<' => State::TagOpen,
            _ => State::Data,
        },
        State::TagOpen => match c {
            c if c.is_ascii_alphabetic() => State::TagName,
            '/' => State::EndTagOpen,
            '!' => State::MarkupDeclarationOpen(0),
            '?' => return Err(State::BogusComment),
            _ => return Err(State::Data),
        },
        State::EndTagOpen => match c {
            c if c.is_ascii_alphabetic() => State::TagName,
            '>' => State::Data,
            _ => return Err(State::BogusComment),
        },
        State::TagName => match c {
            _ if space => State::BeforeAttributeName,
            '/' => State::SelfClosingStartTag,
            '>' => State::Data,
            _ => State::TagName,
        },
        State::BeforeAttributeName => match c {
            _ if space => State::BeforeAttributeName,
            '/' | '>' => return Err(State::AfterAttributeName),
            '=' => State::AttributeName,
            _ => return Err(State::AttributeName),
        },
        State::AttributeName => match c {
            _ if space => return Err(State::AfterAttributeName),
            '/' | '>' => return Err(State::AfterAttributeName),
            '=' => State::BeforeAttributeValue,
            _ => State::AttributeName,
        },
        State::AfterAttributeName => match c {
            _ if space => State::AfterAttributeName,
            '/' => State::SelfClosingStartTag,
            '=' => State::BeforeAttributeValue,
            '>' => State::Data,
            _ => return Err(State::AttributeName),
        },
        State::BeforeAttributeValue => match c {
            _ if space => State::BeforeAttributeValue,
            '"' | '\'' => State::AttributeValueQuoted(c),
            '>' => State::Data,
            _ => return Err(State::AttributeValueUnquoted),
        },
        State::AttributeValueQuoted(quote) => {
            if c == quote {
                State::AfterAttributeValueQuoted
            } else {
                State::AttributeValueQuoted(quote)
            }
        }
        State::AttributeValueUnquoted => match c {
            _ if space => State::BeforeAttributeName,
            '>' => State::Data,
            _ => State::AttributeValueUnquoted,
        },
        State::AfterAttributeValueQuoted => match c {
            _ if space => State::BeforeAttributeName,
            '/' => State::SelfClosingStartTag,
            '>' => State::Data,
            _ => return Err(State::BeforeAttributeName),
        },
        State::SelfClosingStartTag => match c {
            '>' => State::Data,
            _ => return Err(State::BeforeAttributeName),
        },
        State::MarkupDeclarationOpen(dashes) => match (c, dashes) {
            ('-', 0) => State::MarkupDeclarationOpen(1),
            ('-', _) => State::CommentStart,
            _ => return Err(State::BogusComment),
        },
        State::CommentStart => match c {
            '-' => State::CommentStartDash,
            '>' => State::Data,
            _ => return Err(State::Comment),
        },
        State::CommentStartDash => match c {
            '-' => State::CommentEnd,
            '>' => State::Data,
            _ => return Err(State::Comment),
        },
        State::Comment => match c {
            '-' => State::CommentEndDash,
            _ => State::Comment,
        },
        State::CommentEndDash => match c {
            '-' => State::CommentEnd,
            _ => return Err(State::Comment),
        },
        State::CommentEnd => match c {
            '>' => State::Data,
            '!' => State::CommentEndBang,
            '-' => State::CommentEnd,
            _ => return Err(State::Comment),
        },
        State::CommentEndBang => match c {
            '-' => State::CommentEndDash,
            '>' => State::Data,
            _ => return Err(State::Comment),
        },
        State::BogusComment => match c {
            '>' => State::Data,
            _ => State::BogusComment,
        },
    })
}
