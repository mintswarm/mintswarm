//! The neutraliser: it finds the source references in a text the factory is about to write, and
//! rewrites them by the rule of the text's surface, so that no write creates a link on a source
//! tracker.
//!
//! A source reference is `owner/repo#N`, or a GitHub issue or pull URL (bare, as an autolink or
//! as a Markdown link destination), naming a source repository; or a bare `#N` or `GH-N` where
//! bare numbers resolve to a source, because the landing repository is one. When the landing
//! repository is a fork of a source, a bare number on the commit and squash surfaces travels
//! upstream unqualified, so it is qualified to `owner/fork#N`.
//!
//! On a Markdown surface (every surface but the commit and squash texts) the text is read as
//! GitHub renders it: backslash escapes and character references are decoded, raw HTML is
//! known, and a reference written with escapes or references is rewritten whole.
//!
//! [`mode_for`] gives each surface its mode. [`NeutraliserMode::Drop`] replaces every source
//! reference, in code or not, by [`DROP_MARKER`]. [`NeutraliserMode::Span`] puts each one GitHub
//! would render as text into a code span, and removes it where the classifier cannot say how
//! GitHub pairs the backticks around it.
//!
//! The same scanner also serves [`references`], the reference finder the tracker seed reads
//! mentions with (design #848 §10): it reports the forms above to every GitHub repository, with
//! bare numbers on the text's home repository, and skips code and HTML comments. Unlike the
//! neutraliser, it reads a reference in [`Class::Unsettled`] text, whose code-span status
//! GitHub's pairing leaves open, as a mention: only text the classifier knows to be code or a
//! comment is skipped.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use crate::markup::{Class, classify};

#[cfg(test)]
mod tests;

/// What [`NeutraliserMode::Drop`] writes in place of a source reference. It holds no digit,
/// `#`, `/`, bracket or backtick, so it never matches a covered form and never rebalances a code
/// span.
pub const DROP_MARKER: &str = "(source reference removed)";

/// A GitHub repository, `owner/name`, kept as given and compared in ASCII lower case.
#[derive(Clone, Debug)]
pub struct RepoLocator {
    text: String,
    slash: usize,
}

/// Why a text is not a repository locator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocatorError {
    /// The text has no `/` between an owner and a name.
    MissingSlash(String),
    /// The owner is empty or holds a character other than an ASCII letter, a digit or `-`.
    InvalidOwner(String),
    /// The name is empty or holds a character other than an ASCII letter, a digit, `.`, `_` or
    /// `-`.
    InvalidName(String),
}

impl fmt::Display for LocatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LocatorError::MissingSlash(text) => write!(f, "{text:?} is not owner/name"),
            LocatorError::InvalidOwner(text) => write!(f, "{text:?} has an invalid owner"),
            LocatorError::InvalidName(text) => write!(f, "{text:?} has an invalid name"),
        }
    }
}

impl std::error::Error for LocatorError {}

fn owner_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-'
}

fn name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')
}

impl RepoLocator {
    /// Parses `owner/name`: the owner of ASCII letters, digits and `-`, the name of ASCII
    /// letters, digits, `.`, `_` and `-`.
    pub fn parse(text: &str) -> Result<RepoLocator, LocatorError> {
        let Some(slash) = text.find('/') else {
            return Err(LocatorError::MissingSlash(text.to_owned()));
        };
        let (owner, name) = (&text[..slash], &text[slash + 1..]);
        if owner.is_empty() || !owner.bytes().all(owner_char) {
            return Err(LocatorError::InvalidOwner(text.to_owned()));
        }
        if name.is_empty() || !name.bytes().all(name_char) {
            return Err(LocatorError::InvalidName(text.to_owned()));
        }
        Ok(RepoLocator {
            text: text.to_owned(),
            slash,
        })
    }

    /// The owner, as given.
    pub fn owner(&self) -> &str {
        &self.text[..self.slash]
    }

    /// The repository name, as given.
    pub fn name(&self) -> &str {
        &self.text[self.slash + 1..]
    }
}

impl PartialEq for RepoLocator {
    fn eq(&self, other: &Self) -> bool {
        self.text.eq_ignore_ascii_case(&other.text)
    }
}

impl Eq for RepoLocator {}

impl Hash for RepoLocator {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for byte in self.text.bytes() {
            state.write_u8(byte.to_ascii_lowercase());
        }
    }
}

impl fmt::Display for RepoLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// A source repository, with the project's code repositories that are forks of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRepo {
    /// The source repository.
    pub locator: RepoLocator,
    /// The project's code repositories that are forks of the source.
    pub forks: Vec<RepoLocator>,
}

/// The project's source repositories: the input the plane and the runner both fill.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceRefs {
    sources: Vec<SourceRepo>,
}

impl SourceRefs {
    /// The sources as given.
    pub fn new(sources: Vec<SourceRepo>) -> Self {
        SourceRefs { sources }
    }

    /// No sources: nothing is a source reference.
    pub fn empty() -> Self {
        SourceRefs::default()
    }

    /// The sources.
    pub fn sources(&self) -> &[SourceRepo] {
        &self.sources
    }

    /// The source `repository` names, as configured, if it is one.
    fn is_source(&self, repository: &RepoLocator) -> Option<&RepoLocator> {
        self.sources
            .iter()
            .map(|source| &source.locator)
            .find(|locator| *locator == repository)
    }

    /// The source `repository` is a fork of, if any.
    fn fork_of(&self, repository: &RepoLocator) -> Option<&SourceRepo> {
        self.sources
            .iter()
            .find(|source| source.forks.contains(repository))
    }
}

/// Where the factory writes a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Surface {
    /// A commit message.
    CommitMessage,
    /// The title of a squash merge commit.
    SquashTitle,
    /// The message of a squash merge commit.
    SquashMessage,
    /// An issue's title or body.
    IssueText,
    /// A comment on an issue or pull request.
    CommentText,
    /// A pull request's title or body.
    PrText,
    /// An artefact.
    Artefact,
}

impl Surface {
    /// Every surface.
    pub const ALL: [Surface; 7] = [
        Surface::CommitMessage,
        Surface::SquashTitle,
        Surface::SquashMessage,
        Surface::IssueText,
        Surface::CommentText,
        Surface::PrText,
        Surface::Artefact,
    ];

    /// Whether the surface's text travels upstream with commits, where a bare number resolves
    /// to the source.
    fn travels_upstream(self) -> bool {
        matches!(
            self,
            Surface::CommitMessage | Surface::SquashTitle | Surface::SquashMessage
        )
    }
}

/// How the neutraliser rewrites a source reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NeutraliserMode {
    /// Replace every source reference by [`DROP_MARKER`].
    Drop,
    /// Put every source reference GitHub would render as text into a code span.
    Span,
}

/// The mode for `surface`: [`NeutraliserMode::Drop`] until the verification report clears the
/// surface for [`NeutraliserMode::Span`].
pub fn mode_for(surface: Surface) -> NeutraliserMode {
    match surface {
        Surface::CommitMessage => NeutraliserMode::Drop,
        Surface::SquashTitle => NeutraliserMode::Drop,
        Surface::SquashMessage => NeutraliserMode::Drop,
        Surface::IssueText => NeutraliserMode::Drop,
        Surface::CommentText => NeutraliserMode::Drop,
        Surface::PrText => NeutraliserMode::Drop,
        Surface::Artefact => NeutraliserMode::Drop,
    }
}

/// An item a reference names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Item {
    /// The repository: from [`find`], the source as configured, or the landing repository for a
    /// bare number; from [`references`], the repository as written, or the home repository for a
    /// bare number.
    pub repository: RepoLocator,
    /// The issue or pull request number.
    pub number: u64,
}

/// What a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FindingKind {
    /// A reference GitHub would link to an item of a source.
    SourceReference,
    /// A bare `#N` or `GH-N` on a fork of a source, on a surface that travels upstream.
    UnqualifiedBare,
}

/// One reference [`find`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// The byte range of the reference in the text: for a link, the whole link.
    pub range: Range<usize>,
    /// What the reference is.
    pub kind: FindingKind,
    /// The item it names.
    pub item: Item,
    /// The class of the text at the reference's start.
    pub class: Class,
    /// Whether the surface's mode forbids the reference as it stands.
    pub forbidden: bool,
}

/// One reference [`references`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The byte range of the reference in the text: for a link, the whole link.
    pub range: Range<usize>,
    /// The item it names.
    pub item: Item,
    /// The class of the text at the reference's start: [`Class::Text`], or [`Class::Unsettled`]
    /// when the classifier cannot say whether GitHub renders it as text or as a code span. The
    /// finder reports both; a caller that wants only settled text filters on this.
    pub class: Class,
}

/// Every reference in `text`, read as Markdown, in text order: `#N` and `GH-N` as items of
/// `home`, `owner/repo#N`, and GitHub issue and pull URLs, bare, autolinked or as link
/// destinations, to any repository. A link gives its destination's item, then the references in
/// its link text. References in code and in HTML comments are left out. A reference in
/// [`Class::Unsettled`] text, which GitHub may render as text or as a code span, is reported,
/// with that class in [`Reference::class`]: only what is known to be code is skipped.
pub fn references(text: &str, home: &RepoLocator) -> Vec<Reference> {
    // The finder has no finding kinds: a bare number is given the neutraliser's
    // `SourceReference` only so that the scanner matches it.
    let scanner = Scanner::new(
        text,
        true,
        home,
        Some(FindingKind::SourceReference),
        Resolver::Any,
    );
    let mut out = Vec::new();
    collect(&scanner.matches(), &mut out);
    out
}

fn collect(matches: &[Match], out: &mut Vec<Reference>) {
    for m in matches {
        if matches!(m.class, Class::Text | Class::Unsettled) {
            out.push(Reference {
                range: m.range.clone(),
                item: m.item.clone(),
                class: m.class,
            });
        }
        if let Form::Link { inner, .. } = &m.form {
            collect(inner, out);
        }
    }
}

/// A text the neutraliser has rewritten for its surface. Only [`neutralise`] builds one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Neutralised(String);

impl Neutralised {
    /// The text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The text, owned.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl AsRef<str> for Neutralised {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Neutralised {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Every source reference in `text` written on `surface` of the `landing` repository, in text
/// order, and on a fork of a source, on the commit and squash surfaces, every unqualified bare
/// `#N` or `GH-N`. Each says whether [`mode_for`] the surface forbids it.
pub fn find(
    text: &str,
    surface: Surface,
    landing: &RepoLocator,
    refs: &SourceRefs,
) -> Vec<Finding> {
    find_in(mode_for(surface), text, surface, landing, refs)
}

/// `text` with its findings rewritten under [`mode_for`] the surface: in
/// [`NeutraliserMode::Drop`] each source reference becomes [`DROP_MARKER`] and a link to a
/// source becomes its link text and the marker; in [`NeutraliserMode::Span`] each one rendered
/// as text goes into a code span; and an unqualified bare number on a fork becomes
/// `owner/fork#N`.
///
/// Every byte outside a finding is copied unchanged, so a text with no finding comes out
/// byte-identical. The function is idempotent, and [`find`] reports nothing forbidden in its
/// output.
pub fn neutralise(
    text: &str,
    surface: Surface,
    landing: &RepoLocator,
    refs: &SourceRefs,
) -> Neutralised {
    neutralise_in(mode_for(surface), text, surface, landing, refs)
}

/// Every finding [`find`] would report for `text` on `surface`, but under `mode` instead of
/// [`mode_for`] the surface: each says whether `mode` forbids it.
pub fn find_in_mode(
    mode: NeutraliserMode,
    text: &str,
    surface: Surface,
    landing: &RepoLocator,
    refs: &SourceRefs,
) -> Vec<Finding> {
    find_in(mode, text, surface, landing, refs)
}

/// `text` rewritten as [`neutralise`] would rewrite it for `surface`, but under `mode` instead
/// of [`mode_for`] the surface.
///
/// It gives a plain `String`, never a [`Neutralised`], so no write that takes only a
/// [`Neutralised`] can take a text rewritten in a mode its surface does not have. Like
/// [`neutralise`], it is idempotent, and [`find_in_mode`] in the same mode reports nothing
/// forbidden in its output.
pub fn neutralise_in_mode(
    mode: NeutraliserMode,
    text: &str,
    surface: Surface,
    landing: &RepoLocator,
    refs: &SourceRefs,
) -> String {
    neutralise_in(mode, text, surface, landing, refs).into_string()
}

fn find_in(
    mode: NeutraliserMode,
    text: &str,
    surface: Surface,
    landing: &RepoLocator,
    refs: &SourceRefs,
) -> Vec<Finding> {
    let scanner = Scanner::for_surface(text, surface, landing, refs);
    let mut findings = Vec::new();
    flatten(&scanner.matches(), mode, &mut findings);
    findings
}

fn flatten(matches: &[Match], mode: NeutraliserMode, out: &mut Vec<Finding>) {
    for m in matches {
        let forbidden = match (mode, m.kind) {
            (NeutraliserMode::Drop, _) | (_, FindingKind::UnqualifiedBare) => true,
            (NeutraliserMode::Span, FindingKind::SourceReference) => m.class != Class::Code,
        };
        out.push(Finding {
            range: m.range.clone(),
            kind: m.kind,
            item: m.item.clone(),
            class: m.class,
            forbidden,
        });
        if let Form::Link { inner, .. } = &m.form {
            flatten(inner, mode, out);
        }
    }
}

fn neutralise_in(
    mode: NeutraliserMode,
    text: &str,
    surface: Surface,
    landing: &RepoLocator,
    refs: &SourceRefs,
) -> Neutralised {
    let scanner = Scanner::for_surface(text, surface, landing, refs);
    let matches = scanner.matches();
    let mut writer = Writer {
        text,
        mode,
        landing,
        out: String::with_capacity(text.len()),
    };
    writer.rewrite(0..text.len(), &matches);
    Neutralised(writer.out)
}

/// How a reference was written.
#[derive(Debug)]
enum Form {
    /// A Markdown link or image to a source: its link text, the references inside it, and the
    /// destination.
    Link {
        text: Range<usize>,
        inner: Vec<Match>,
        destination: Range<usize>,
    },
    /// Any other form, rewritten as a whole.
    Plain,
}

/// A reference the scanner matched.
#[derive(Debug)]
struct Match {
    range: Range<usize>,
    form: Form,
    kind: FindingKind,
    item: Item,
    class: Class,
}

/// A Markdown link or image to a source: its range, link text, destination and item.
struct Link {
    range: Range<usize>,
    text: Range<usize>,
    destination: Range<usize>,
    item: Item,
}

/// What a candidate at one position turned out to be.
enum Candidate {
    /// A reference, to report.
    Found(Match),
    /// A URL token with a domain that names no source, up to this byte. Inside it a qualified
    /// reference, a link, an autolink and a URL naming a source are still matched, but no bare
    /// number, which would be part of the URL.
    Token(usize),
}

/// Scans a text for references. On a Markdown surface it reads the text as GitHub renders it:
/// backslash escapes and character references are decoded into `text`, each decoded byte maps
/// back to the raw bytes it came from, and every match is given back in raw ranges.
struct Scanner<'a> {
    /// The decoded text the scan reads.
    text: String,
    /// For each byte of `text`, the raw byte range of the character it belongs to.
    spans: Vec<Range<usize>>,
    /// The raw text's length.
    raw_len: usize,
    /// The classes of the raw text.
    classes: Vec<(Range<usize>, Class)>,
    /// For each raw byte, whether it lies in raw HTML, where nothing is autolinked; empty off
    /// Markdown surfaces.
    html: Vec<bool>,
    landing: &'a RepoLocator,
    /// Which repository a qualified reference or an issue or pull URL names, if any counts.
    resolver: Resolver<'a>,
    /// What a bare `#N` or `GH-N` is on this surface and landing repository, if anything.
    bare: Option<FindingKind>,
}

fn word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Which repositories the scanner reports references to.
enum Resolver<'a> {
    /// Only the project's sources, as the neutraliser reads them: a reference names the source
    /// as configured.
    Sources(&'a SourceRefs),
    /// Every GitHub repository, as written, for the reference finder.
    Any,
}

impl Resolver<'_> {
    /// The repository a reference to `locator` names, or `None` when it does not count.
    fn repository(&self, locator: &RepoLocator) -> Option<RepoLocator> {
        match self {
            Resolver::Sources(refs) => refs.is_source(locator).cloned(),
            Resolver::Any => Some(locator.clone()),
        }
    }
}

impl<'a> Scanner<'a> {
    /// The neutraliser's scanner for `surface` of the `landing` repository: source references
    /// only, and bare numbers by whether `landing` is a source or a fork of one.
    fn for_surface(
        text: &'a str,
        surface: Surface,
        landing: &'a RepoLocator,
        refs: &'a SourceRefs,
    ) -> Self {
        let bare = if refs.is_source(landing).is_some() {
            Some(FindingKind::SourceReference)
        } else if refs.fork_of(landing).is_some() && surface.travels_upstream() {
            Some(FindingKind::UnqualifiedBare)
        } else {
            None
        };
        // Commit and squash texts are not rendered as Markdown, so they are read as written.
        let markdown = !surface.travels_upstream();
        Scanner::new(text, markdown, landing, bare, Resolver::Sources(refs))
    }

    /// A scanner of `text`, read as Markdown when `markdown`, whose bare numbers are `bare`
    /// items of `landing` and whose other references count by `resolver`.
    fn new(
        text: &'a str,
        markdown: bool,
        landing: &'a RepoLocator,
        bare: Option<FindingKind>,
        resolver: Resolver<'a>,
    ) -> Self {
        let (decoded, spans) = if markdown {
            decode(text)
        } else {
            let spans = text
                .char_indices()
                .flat_map(|(k, c)| std::iter::repeat_n(k..k + c.len_utf8(), c.len_utf8()))
                .collect();
            (text.to_owned(), spans)
        };
        Scanner {
            text: decoded,
            spans,
            raw_len: text.len(),
            classes: classify(text),
            html: if markdown { html(text) } else { Vec::new() },
            landing,
            resolver,
            bare,
        }
    }

    fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    /// The raw byte range a decoded range came from.
    fn raw(&self, range: Range<usize>) -> Range<usize> {
        if range.is_empty() {
            let at = self
                .spans
                .get(range.start)
                .map_or(self.raw_len, |span| span.start);
            return at..at;
        }
        self.spans[range.start].start..self.spans[range.end - 1].end
    }

    /// Whether the decoded character at `at` is written as itself, not escaped or encoded, so
    /// that it can be Markdown syntax.
    fn literal(&self, at: usize) -> bool {
        if !self.text.is_char_boundary(at) {
            return false;
        }
        let length = self.next(at).map_or(1, char::len_utf8);
        self.spans.get(at).is_some_and(|span| span.len() == length)
    }

    /// The scan of the whole text, in raw ranges.
    fn matches(&self) -> Vec<Match> {
        let found = self.scan(0..self.text.len());
        found.into_iter().map(|m| self.to_raw(m)).collect()
    }

    fn to_raw(&self, m: Match) -> Match {
        let form = match m.form {
            Form::Link {
                text,
                inner,
                destination,
            } => Form::Link {
                text: self.raw(text),
                inner: inner.into_iter().map(|m| self.to_raw(m)).collect(),
                destination: self.raw(destination),
            },
            Form::Plain => Form::Plain,
        };
        Match {
            range: self.raw(m.range),
            form,
            ..m
        }
    }

    /// The class of the raw text at decoded byte `at`.
    fn class(&self, at: usize) -> Class {
        let at = self.raw(at..at + 1).start;
        let k = self.classes.partition_point(|(range, _)| range.end <= at);
        self.classes.get(k).map_or(Class::Text, |(_, class)| *class)
    }

    /// Whether every raw byte of the decoded `range` is of `class`.
    fn uniform(&self, range: Range<usize>, class: Class) -> bool {
        let range = self.raw(range);
        let first = self.classes.partition_point(|(r, _)| r.end <= range.start);
        self.classes[first..]
            .iter()
            .take_while(|(r, _)| r.start < range.end)
            .all(|(_, was)| *was == class)
    }

    fn byte(&self, at: usize) -> Option<u8> {
        self.bytes().get(at).copied()
    }

    fn prev(&self, at: usize) -> Option<char> {
        self.text[..at].chars().next_back()
    }

    fn next(&self, at: usize) -> Option<char> {
        self.text[at..].chars().next()
    }

    fn starts_with(&self, at: usize, pattern: &str) -> bool {
        self.bytes()
            .get(at..at + pattern.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(pattern.as_bytes()))
    }

    /// The references in `range`, in order; a match consumes its bytes.
    fn scan(&self, range: Range<usize>) -> Vec<Match> {
        let mut found = Vec::new();
        let mut at = range.start;
        // Whether `at` directly follows a match, where the rewritten text gives a boundary.
        let mut after = false;
        // The end of the URL token naming no source that `at` lies in, if any.
        let mut token = at;
        while at < range.end {
            match self.candidate(at, range.end, after, at < token) {
                Some(Candidate::Found(m)) => {
                    at = m.range.end;
                    found.push(m);
                    after = true;
                    // A rewrite ends the token: the marker holds a space and a code span a
                    // backtick, so the rest is scanned as plain text, as a second pass sees it.
                    token = token.min(at);
                }
                Some(Candidate::Token(end)) => {
                    token = end;
                    at += self.next(at).map_or(1, char::len_utf8);
                    after = false;
                }
                None => {
                    at += self.next(at).map_or(1, char::len_utf8);
                    after = false;
                }
            }
        }
        found
    }

    /// What starts at `at`; `inside` when `at` lies in a URL token naming no source, where a URL
    /// counts only when it names a source, and a bare number not at all.
    fn candidate(&self, at: usize, end: usize, after: bool, inside: bool) -> Option<Candidate> {
        let found = |range: Range<usize>, form: Form, kind: FindingKind, item: Item| {
            Candidate::Found(Match {
                class: self.class(range.start),
                range,
                form,
                kind,
                item,
            })
        };
        if let Some(Link {
            range,
            text,
            destination,
            item,
        }) = self.link(at, end)
        {
            let inner = self.scan(text.clone());
            let form = Form::Link {
                text,
                inner,
                destination,
            };
            return Some(found(range, form, FindingKind::SourceReference, item));
        }
        if let Some((range, item)) = self.autolink(at, end) {
            return Some(found(
                range,
                Form::Plain,
                FindingKind::SourceReference,
                item,
            ));
        }
        if let Some((token, item)) = self
            .url(at, end)
            .filter(|(_, item)| !inside || item.is_some())
        {
            return Some(match item {
                Some(item) => found(token, Form::Plain, FindingKind::SourceReference, item),
                None => Candidate::Token(token.end),
            });
        }
        let boundary = |excluded: &[char]| {
            after
                || self
                    .prev(at)
                    .is_none_or(|c| !(word(Some(c)) || excluded.contains(&c)))
        };
        // A qualified reference that names no source is not skipped: the scan goes on inside
        // it, where the boundary rules keep `owner/other#1` itself untouched.
        if boundary(&['/', '-'])
            && let Some((stop, locator, number)) = self.qualified(at, end)
            && let Some(repository) = self.resolver.repository(&locator)
        {
            let item = Item { repository, number };
            return Some(found(
                at..stop,
                Form::Plain,
                FindingKind::SourceReference,
                item,
            ));
        }
        if inside {
            return None;
        }
        let kind = self.bare?;
        let digits_from = if self.byte(at) == Some(b'#') && boundary(&['&', '/', '#']) {
            at + 1
        } else if self.starts_with(at, "gh-") && boundary(&[]) {
            at + 3
        } else {
            return None;
        };
        let (stop, number) = self.number(digits_from, end)?;
        let item = Item {
            repository: self.landing.clone(),
            number,
        };
        Some(found(at..stop, Form::Plain, kind, item))
    }

    /// The digits at `from`, followed by a non-word character, a source URL or the end: where
    /// they stop and their value.
    fn number(&self, from: usize, end: usize) -> Option<(usize, u64)> {
        let digits = self.bytes()[from..end]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let stop = from + digits;
        // A source URL right after the digits is rewritten, which leaves them at a boundary.
        let follows = || matches!(self.url(stop, end), Some((_, Some(_))));
        if digits == 0 || (word(self.next(stop).filter(|_| stop < end)) && !follows()) {
            return None;
        }
        let number = self.text[from..stop].parse().ok()?;
        Some((stop, number))
    }

    /// `owner/repo#N` at `at`: where it stops, the repository and the number.
    fn qualified(&self, at: usize, end: usize) -> Option<(usize, RepoLocator, u64)> {
        let span = |from: usize, accept: fn(u8) -> bool| {
            from + self.bytes()[from..end]
                .iter()
                .take_while(|b| accept(**b))
                .count()
        };
        let slash = span(at, owner_char);
        if slash == at || self.byte(slash) != Some(b'/') {
            return None;
        }
        let hash = span(slash + 1, name_char);
        if hash == slash + 1 || self.byte(hash) != Some(b'#') || hash + 1 >= end {
            return None;
        }
        let (stop, number) = self.number(hash + 1, end)?;
        let locator = RepoLocator::parse(&self.text[at..hash]).ok()?;
        Some((stop, locator, number))
    }

    /// A Markdown link or image at `at`, on one line, whose unescaped `[` lies outside code,
    /// whose part from `]` to `)` is of the class of the `[`, and whose destination is one source
    /// URL token. Its link text is given without surrounding whitespace.
    fn link(&self, at: usize, end: usize) -> Option<Link> {
        // Only a character written as itself is syntax: an escaped or encoded `[` is text.
        let syntax = |k: usize, b: u8| self.byte(k) == Some(b) && self.literal(k);
        let open = if syntax(at, b'[') {
            at
        } else if syntax(at, b'!') && syntax(at + 1, b'[') {
            at + 1
        } else {
            return None;
        };
        if self.class(open) == Class::Code {
            return None;
        }
        let close = self.label_end(open + 1, end)?;
        if !syntax(close + 1, b'(') {
            return None;
        }
        let mut k = self.skip_space(close + 2, end);
        let destination = if syntax(k, b'<') {
            let gt = (k + 1..end)
                .find(|j| matches!(self.bytes()[*j], b'<' | b'\n') || syntax(*j, b'>'))?;
            if !syntax(gt, b'>') {
                return None;
            }
            let destination = k + 1..gt;
            k = gt + 1;
            destination
        } else {
            let from = k;
            let mut depth = 0usize;
            while k < end {
                match self.bytes()[k] {
                    b if b.is_ascii_whitespace() || b.is_ascii_control() => break,
                    _ if !self.literal(k) => {}
                    b'(' => depth += 1,
                    b')' if depth == 0 => break,
                    b')' => depth -= 1,
                    _ => {}
                }
                k += 1;
            }
            from..k.min(end)
        };
        k = self.skip_space(k, end);
        if let Some(quote) = self
            .byte(k)
            .filter(|b| matches!(b, b'"' | b'\'' | b'(') && self.literal(k))
        {
            let closer = if quote == b'(' { b')' } else { quote };
            k += 1;
            while k < end && !syntax(k, closer) {
                if self.bytes()[k] == b'\n' {
                    return None;
                }
                k += 1;
            }
            k = self.skip_space(k + 1, end);
        }
        if k >= end || !syntax(k, b')') || !self.uniform(close..k + 1, self.class(open)) {
            return None;
        }
        // The destination is the whole of one URL token, so that nothing in it escapes the
        // scan once the link is gone.
        let (token, item) = self.url(destination.start, destination.end)?;
        if token != destination {
            return None;
        }
        let item = item?;
        let label = &self.text[open + 1..close];
        let from = open + 1 + label.len() - label.trim_start().len();
        let text = from..from + label.trim().len();
        Some(Link {
            range: at..k + 1,
            text,
            destination,
            item,
        })
    }

    /// The `]` closing a link label that starts at `from`, by the depth of the brackets written
    /// as themselves, on the same line.
    fn label_end(&self, from: usize, end: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut k = from;
        while k < end {
            match self.bytes()[k] {
                b'\n' => return None,
                _ if !self.literal(k) => {}
                b'[' => depth += 1,
                b']' if depth == 0 => return Some(k),
                b']' => depth -= 1,
                _ => {}
            }
            k += 1;
        }
        None
    }

    /// Where the spaces and tabs at `from` end.
    fn skip_space(&self, from: usize, end: usize) -> usize {
        from + self.bytes()[from.min(end)..end]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count()
    }

    /// An autolink `<URL>` at `at`, outside code and of one class throughout, whose inside is
    /// one source URL token.
    fn autolink(&self, at: usize, end: usize) -> Option<(Range<usize>, Item)> {
        if self.byte(at) != Some(b'<') || !self.literal(at) || self.class(at) == Class::Code {
            return None;
        }
        let gt = (at + 1..end).find(|k| {
            let b = self.bytes()[*k];
            b == b'>' || b == b'<' || b.is_ascii_whitespace()
        })?;
        if self.bytes()[gt] != b'>' || !self.literal(gt) {
            return None;
        }
        if !(self.starts_with(at + 1, "http://") || self.starts_with(at + 1, "https://"))
            || !self.uniform(at..gt + 1, self.class(at))
        {
            return None;
        }
        // The inside is the whole of one URL token, so that nothing in it escapes the scan
        // once the autolink is rewritten.
        let (token, item) = self.url(at + 1, gt)?;
        if token != (at + 1..gt) {
            return None;
        }
        Some((at..gt + 1, item?))
    }

    /// A URL token at `at`: its range, and the item when it is a source issue or pull URL. A
    /// source URL counts wherever it sits. A token that names no source turns bare numbers off
    /// inside it, so it counts only where cmark-gfm's autolink extension certainly links it (see
    /// [`Scanner::autolinked`]); anything in doubt is scanned as plain text.
    fn url(&self, at: usize, end: usize) -> Option<(Range<usize>, Option<Item>)> {
        let scheme = self.starts_with(at, "http://") || self.starts_with(at, "https://");
        if !(scheme || self.starts_with(at, "www.") || self.starts_with(at, "github.com/")) {
            return None;
        }
        // A source URL is read as far as it can go, through escapes and character
        // references, as a link destination or an attribute decodes them.
        let full = self.token(at, end, false);
        if let Some(item) = self.source_url(&self.text[full.clone()]) {
            return Some((full, Some(item)));
        }
        // A token that names no source ends where a decoded character starts, since cmark-gfm
        // gives each escape and reference a text node of its own and autolinks within one node.
        let token = self.token(at, end, true);
        self.autolinked(at, scheme).then_some((token, None))
    }

    /// The URL token at `at`, up to `end`; with `rendered`, it also ends before a character
    /// that is escaped or encoded.
    fn token(&self, at: usize, end: usize, rendered: bool) -> Range<usize> {
        // The token ends at any whitespace or control character, Unicode included, where
        // cmark-gfm ends a link at ASCII whitespace (0x09-0x0D, 0x20) or `<`. Every other stop
        // only ends it earlier, which leaves more to the plain scan.
        let stop = self.text[at..end]
            .char_indices()
            .find(|(k, c)| {
                c.is_whitespace()
                    || c.is_control()
                    || matches!(c, '<' | '>' | '`' | '"' | '\'' | '|' | '\\')
                    || self.bytes()[at + k..].starts_with(b"-->")
                    || (rendered && *k > 0 && !self.literal(at + k))
            })
            .map_or(end, |(k, _)| at + k);
        // A `)` or `]` ends the token where it is unbalanced within it; cmark-gfm only trims
        // unbalanced trailing `)`, so this is never longer.
        let (mut parens, mut brackets) = (0usize, 0usize);
        let mut stop_at = stop;
        for k in at..stop {
            match self.bytes()[k] {
                b'(' => parens += 1,
                b'[' => brackets += 1,
                b')' if parens == 0 => {
                    stop_at = k;
                    break;
                }
                b']' if brackets == 0 => {
                    stop_at = k;
                    break;
                }
                b')' => parens -= 1,
                b']' => brackets -= 1,
                _ => {}
            }
        }
        at..at + trim_link_end(&self.text[at..stop_at]).len()
    }

    /// Whether cmark-gfm's autolink extension certainly links the URL-like text at `at`, by
    /// conditions each at most as permissive as its rule, so that any doubt means plain text:
    ///
    /// - `www.`: `www_match` compares the bytes `www.` exactly, so the prefix is lower case.
    /// - Before `www.`: `www_match` accepts the start of the text, `cmark_isspace` (ASCII
    ///   0x09-0x0D and 0x20 only) or one of `*`, `_`, `~` and `(`.
    /// - A scheme: `url_match` rewinds over the ASCII letters before `://`, and
    ///   `sd_autolink_issafe` then accepts only a known scheme, compared without case; so no
    ///   ASCII letter may precede `http` or `https` (`ftp` is left to the plain scan).
    /// - The domain: `sd_autolink_issafe` needs an ASCII alphanumeric straight after `://`, and
    ///   `check_domain` reads letters, digits, `-`, `_` and `.` and refuses a `_` in the last two
    ///   labels. The same is required after `www.`, where `check_domain` is looser. Where
    ///   `check_domain` also reads non-ASCII host characters, a domain that holds any is not
    ///   counted at all.
    /// - A scheme-less `github.com/` is never autolinked.
    /// - Raw HTML: cmark-gfm does not autolink in an HTML block, so on a Markdown surface no
    ///   text counts from a line that opens with an HTML tag to the next blank line, nor on a
    ///   line that holds a tag anywhere.
    fn autolinked(&self, at: usize, scheme: bool) -> bool {
        if self.html.get(self.raw(at..at + 1).start) == Some(&true) {
            return false;
        }
        let from = if scheme {
            let Some(k) = self.text[at..].find("://") else {
                return false;
            };
            if self.prev(at).is_some_and(|c| c.is_ascii_alphabetic()) {
                return false;
            }
            at + k + 3
        } else {
            if !self.bytes()[at..].starts_with(b"www.") {
                return false;
            }
            let before = self.prev(at).is_none_or(|c| {
                matches!(
                    c,
                    '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '*' | '_' | '~' | '('
                )
            });
            if !before {
                return false;
            }
            at + 4
        };
        let rest = &self.bytes()[from.min(self.bytes().len())..];
        if !rest.first().is_some_and(u8::is_ascii_alphanumeric) {
            return false;
        }
        let length = rest
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            .count();
        // `check_domain` reads non-ASCII host characters too, and a `_` past them would count:
        // a domain that goes on with one is in doubt, so it is plain text.
        if rest.get(length).is_some_and(|b| !b.is_ascii()) {
            return false;
        }
        let domain = &self.text[from..from + length];
        !domain
            .split('.')
            .rev()
            .take(2)
            .any(|label| label.contains('_'))
    }

    /// The item a URL names, when the resolver counts its repository (with the neutraliser's
    /// resolver, a source): `http` or `https` (or no scheme), the host `github.com` or
    /// `www.github.com`, then `/owner/repo/issues/N` or `/pull/N`, and anything after the number,
    /// which is part of the reference.
    fn source_url(&self, url: &str) -> Option<Item> {
        let rest = strip_prefix("https://", url)
            .or_else(|| strip_prefix("http://", url))
            .unwrap_or(url);
        let rest = strip_prefix("www.", rest).unwrap_or(rest);
        let rest = percent_decode(strip_prefix("github.com/", rest)?);
        let rest = rest.as_str();
        let mut parts = rest.splitn(4, '/');
        let (owner, name, kind, tail) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if !(kind.eq_ignore_ascii_case("issues") || kind.eq_ignore_ascii_case("pull")) {
            return None;
        }
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let number = tail[..digits].parse().ok()?;
        let locator = RepoLocator::parse(&format!("{owner}/{name}")).ok()?;
        let repository = self.resolver.repository(&locator)?;
        Some(Item { repository, number })
    }
}

/// `text` with each `%XX` that encodes an ASCII character decoded, as a resolver may read a
/// path. Decoding only lets more text match, which errs towards dropping.
fn percent_decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(k) = rest.find('%') {
        out.push_str(&rest[..k]);
        let hex = rest
            .get(k + 1..k + 3)
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex.filter(u8::is_ascii) {
            Some(byte) => {
                out.push(char::from(byte));
                rest = &rest[k + 3..];
            }
            None => {
                out.push('%');
                rest = &rest[k + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The named character references that decode to ASCII characters, or to a no-break space;
/// `&fjlig;`, which decodes to two, is handled by [`decode`].
const ENTITIES: &[(&str, char)] = &[
    ("Tab", '\t'),
    ("NewLine", '\n'),
    ("excl", '!'),
    ("quot", '"'),
    ("QUOT", '"'),
    ("num", '#'),
    ("dollar", '$'),
    ("percnt", '%'),
    ("amp", '&'),
    ("AMP", '&'),
    ("apos", '\''),
    ("lpar", '('),
    ("rpar", ')'),
    ("ast", '*'),
    ("midast", '*'),
    ("plus", '+'),
    ("comma", ','),
    ("period", '.'),
    ("sol", '/'),
    ("colon", ':'),
    ("semi", ';'),
    ("lt", '<'),
    ("LT", '<'),
    ("equals", '='),
    ("gt", '>'),
    ("GT", '>'),
    ("quest", '?'),
    ("commat", '@'),
    ("lsqb", '['),
    ("lbrack", '['),
    ("bsol", '\\'),
    ("rsqb", ']'),
    ("rbrack", ']'),
    ("Hat", '^'),
    ("lowbar", '_'),
    ("UnderBar", '_'),
    ("grave", '`'),
    ("DiacriticalGrave", '`'),
    ("lcub", '{'),
    ("lbrace", '{'),
    ("verbar", '|'),
    ("vert", '|'),
    ("VerticalLine", '|'),
    ("rcub", '}'),
    ("rbrace", '}'),
    ("nbsp", '\u{a0}'),
    ("NonBreakingSpace", '\u{a0}'),
];

/// The character reference at the start of `text`, `&` included: the character it decodes to
/// and its length. Decimal and hexadecimal references decode as CommonMark does, an invalid
/// code point to U+FFFD; named ones only from [`ENTITIES`].
fn reference(text: &str) -> Option<(char, usize)> {
    let body = text.strip_prefix('&')?;
    let semi = body.find(';')?;
    let name = &body[..semi];
    let length = semi + 2;
    if let Some(number) = name.strip_prefix('#') {
        let (digits, radix, most) = match number.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16, 6),
            None => (number, 10, 7),
        };
        let valid = (1..=most).contains(&digits.len()) && digits.chars().all(|c| c.is_digit(radix));
        if !valid {
            return None;
        }
        let code = u32::from_str_radix(digits, radix).ok()?;
        let c = char::from_u32(code)
            .filter(|c| *c != '\0')
            .unwrap_or('\u{fffd}');
        return Some((c, length));
    }
    ENTITIES
        .iter()
        .find(|(entity, _)| *entity == name)
        .map(|(_, c)| (*c, length))
}

/// `text` as GitHub renders its characters: each backslash escape of ASCII punctuation and each
/// character reference decoded, with, for each byte of the result, the raw range of the
/// character it came from. Decoding inside code too only lets more text match.
fn decode(text: &str) -> (String, Vec<Range<usize>>) {
    let mut out = String::with_capacity(text.len());
    let mut spans = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let next = text[at + c.len_utf8()..].chars().next();
        // `&fjlig;` is the one named reference that decodes to two ASCII characters.
        if text[at..].starts_with("&fjlig;") {
            out.push_str("fj");
            spans.extend([at..at + 7, at..at + 7]);
            at += 7;
            continue;
        }
        let (decoded, length) = match c {
            '\\' if next.is_some_and(|n| n.is_ascii_punctuation()) => (next.unwrap_or('\\'), 2),
            '&' => reference(&text[at..]).unwrap_or(('&', 1)),
            _ => (c, c.len_utf8()),
        };
        out.push(decoded);
        spans.extend(std::iter::repeat_n(at..at + length, decoded.len_utf8()));
        at += length;
    }
    (out, spans)
}

/// For each byte of `text`, whether it may lie in raw HTML, where cmark-gfm autolinks nothing:
/// from any line that holds a tag up to the next blank line.
fn html(text: &str) -> Vec<bool> {
    let mut marks = Vec::with_capacity(text.len());
    let mut block = false;
    for line in text.split_inclusive('\n') {
        let inline = line.match_indices('<').any(|(k, _)| tag(&line[k..]));
        if line.trim().is_empty() {
            block = false;
        } else {
            // A tag anywhere on the line may open a block, as after a list marker or a quote
            // marker, so it opens one up to the next blank line.
            let start = line.trim_start_matches([' ', '\t', '>']);
            block |= tag(start) || inline;
        }
        marks.extend(std::iter::repeat_n(block, line.len()));
    }
    marks
}

/// Whether `text` starts with an HTML tag opener: `<` and `!`, `/` or `?`, or `<` and a tag
/// name of ASCII letters, digits and `-` ended by whitespace, `>`, `/` or the end.
fn tag(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    match rest.chars().next() {
        Some('!' | '/' | '?') => true,
        Some(c) if c.is_ascii_alphabetic() => {
            let name = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
                .count();
            rest[name..]
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || c == '>' || c == '/')
        }
        _ => false,
    }
}

/// `token` without the trailing characters cmark-gfm's `autolink_delim` drops: `?`, `!`, `.`,
/// `,`, `:`, `*`, `_`, `~`, quotes and `;`, and an entity such as `&amp;` at the end.
fn trim_link_end(token: &str) -> &str {
    let mut end = token.len();
    loop {
        let head = &token[..end];
        let Some(last) = head.chars().next_back() else {
            return head;
        };
        if "?!.,:*_~'\"".contains(last) {
            end -= 1;
        } else if last == ';' {
            let name = head[..end - 1]
                .bytes()
                .rev()
                .take_while(u8::is_ascii_alphabetic)
                .count();
            end -= 1;
            if name > 0 && head[..end - name].ends_with('&') {
                end -= name + 1;
            }
        } else {
            return head;
        }
    }
}

/// `s` without `prefix`, compared in ASCII lower case.
fn strip_prefix<'s>(prefix: &str, s: &'s str) -> Option<&'s str> {
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}

/// Writes the rewritten text.
struct Writer<'a> {
    text: &'a str,
    mode: NeutraliserMode,
    landing: &'a RepoLocator,
    out: String,
}

impl Writer<'_> {
    /// Copies `range` with `matches`, which lie in it in order, rewritten.
    fn rewrite(&mut self, range: Range<usize>, matches: &[Match]) {
        let mut at = range.start;
        for m in matches {
            self.out.push_str(&self.text[at..m.range.start]);
            self.replace(m);
            at = m.range.end;
        }
        self.out.push_str(&self.text[at..range.end]);
    }

    fn replace(&mut self, m: &Match) {
        if m.kind == FindingKind::UnqualifiedBare {
            let qualified = format!("{}#{}", self.landing, m.item.number);
            self.out.push_str(&qualified);
            return;
        }
        let span = self.mode == NeutraliserMode::Span;
        match &m.form {
            Form::Link {
                text,
                inner,
                destination,
            } => {
                // In `Span`, a link that starts its line puts the destination first, so that its
                // link text cannot open a block there and change how the line is read.
                let line = self.text[..m.range.start].rfind('\n').map_or(0, |k| k + 1);
                let first = span
                    && self.text[line..m.range.start]
                        .chars()
                        .all(|c| matches!(c, ' ' | '\t' | '>'));
                if first {
                    self.replacement(m.class, destination.clone(), text.start);
                    self.out.push(' ');
                    self.rewrite(text.clone(), inner);
                    // A space in place of the `)` keeps what follows at a boundary.
                    if self.text[m.range.end..]
                        .chars()
                        .next()
                        .is_some_and(|c| !c.is_whitespace())
                    {
                        self.out.push(' ');
                    }
                } else {
                    self.rewrite(text.clone(), inner);
                    self.out.push(' ');
                    self.replacement(m.class, destination.clone(), m.range.end);
                }
            }
            Form::Plain if !span => self.out.push_str(DROP_MARKER),
            Form::Plain => match m.class {
                Class::Code => self.out.push_str(&self.text[m.range.clone()]),
                Class::Text => self.wrap(m.range.clone(), m.range.end),
                Class::Comment | Class::Unsettled => self.out.push_str(DROP_MARKER),
            },
        }
    }

    /// What a link's destination becomes: in `Span` and rendered as text, the destination in
    /// a code span; otherwise the marker. `after` is where the text goes on.
    fn replacement(&mut self, class: Class, destination: Range<usize>, after: usize) {
        if self.mode == NeutraliserMode::Span && class == Class::Text {
            self.wrap(destination, after);
        } else {
            self.out.push_str(DROP_MARKER);
        }
    }

    /// Writes `range` in single backticks, spaced from a neighbouring backtick or a preceding
    /// backslash; `after` is where the text goes on.
    fn wrap(&mut self, range: Range<usize>, after: usize) {
        if self.out.ends_with(['`', '\\']) {
            self.out.push(' ');
        }
        self.out.push('`');
        self.out.push_str(&self.text[range]);
        self.out.push('`');
        if self.text[after..].starts_with('`') {
            self.out.push(' ');
        }
    }
}
