//! The reader of `pack.yaml` and the `yaml-*` rules.
//!
//! The text is parsed into yaml-rust2's marked events, from which a value tree is built: a
//! mapping is a [`Json::Object`] whose repeated key keeps its first place and its last value, a
//! sequence a [`Json::Array`], and a scalar is resolved by its tag, its style and, for a plain
//! scalar, its form:
//!
//! - `true` and `false`, in any of the cases `True` and `TRUE`, are booleans;
//! - a decimal, `0x`, `0o` or `0b` integer, with an optional sign and `_` separators, is an
//!   integer;
//! - `.inf`, `.nan` and decimal fractions or exponents are floats; `~`, `null` and the empty
//!   value are null;
//! - a date, with or without a time, is a timestamp, kept as a string;
//! - any other plain scalar, and every quoted or block scalar, is a string.
//!
//! A plain `<<` key is reported and, as yq reads it, merges its mapping, or each mapping of its
//! sequence, under the mapping's own keys, so that the rest of the checks see the merged value.
//!
//! The rules then name every form the README forbids. A value's position is the line and column
//! of its event's mark, 1-based; a block mapping's is its first key's, since the event of its
//! start is marked after that key. The events do not show document markers, `<<` keys hidden by
//! a quoted string, the escapes of a double-quoted string or where a quoted string ends, so a
//! raw-text scan of each line finds them, with quoted strings masked by the spans their marks
//! give. Lines are split at `\r\n`, `\r` and `\n`, as the reader counts them, so positions stay
//! aligned with its marks; a quoted string also ends its line at U+0085, U+2028 or U+2029, which
//! yq counts as line breaks, so a string holding one is a `yaml-multiline-string` violation.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use mintswarm_domain::records::Json;
use regex::Regex;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};

use super::{INT_LIMIT, JsonPath, Part, fixed};
use crate::py::repr_str;

/// The handle yaml-rust2 resolves `!!` to.
const CORE_HANDLE: &str = "tag:yaml.org,2002:";

/// The tags a value may resolve to without an explicit tag being reported as unknown.
const KNOWN_TAGS: [&str; 5] = ["!!map", "!!seq", "!!str", "!!int", "!!bool"];

/// The deepest nesting the reader builds; deeper input is a `yaml-parse` violation rather than a
/// stack overflow.
const MAX_DEPTH: usize = 256;

static INTEGER: LazyLock<Regex> = LazyLock::new(|| fixed(r"\A(?:0|-?[1-9][0-9]*)\z"));
static ANY_INTEGER: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"\A[-+]?(?:[0-9][0-9_]*|0x[0-9a-fA-F_]+|0o[0-7_]+|0b[01_]+)\z"));
static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    fixed(
        r"\A(?:[-+]?(?:\.[0-9]+|[0-9][0-9_]*(?:\.[0-9_]*)?)(?:[eE][-+]?[0-9]+)?|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))\z",
    )
});
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    fixed(
        r"\A[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}(?:(?:[Tt]|[ \t]+)[0-9]{1,2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9]{1,2}(?::[0-9]{2})?))?)?\z",
    )
});
static MARKER: LazyLock<Regex> = LazyLock::new(|| fixed(r"\A(?:---|\.\.\.)(?:[ \t].*)?\z"));
static MERGE: LazyLock<Regex> = LazyLock::new(|| fixed(r"(?:^|[{,\[])\s*(?:-\s+)*<<\s*:"));
static COMMENT: LazyLock<Regex> = LazyLock::new(|| fixed(r"(?:^|\s)#"));
static ANCHOR_BEFORE: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"&(\S+)[ \t]+(?:![^ \t]*[ \t]+)?\z"));
static ALIAS_AT: LazyLock<Regex> = LazyLock::new(|| fixed(r"\A\*([^ \t,\[\]{}]+)"));

/// What reading a `pack.yaml` gives.
#[derive(Debug, Default)]
pub(super) struct Read {
    /// The top-level mapping, or `None` when the text has none.
    pub(super) value: Option<Json>,
    /// The violations of the `yaml-*` rules, with their details.
    pub(super) violations: Vec<(&'static str, String)>,
    /// The `line:column` of each value, by its path.
    pub(super) positions: HashMap<JsonPath, String>,
}

/// Reads `text`, named `name` in the details.
pub(super) fn read(text: &str, name: &str) -> Read {
    let mut events = Events::default();
    let mut parser = Parser::new_from_str(text);
    if let Err(error) = parser.load(&mut events, true) {
        return Read {
            violations: vec![("yaml-parse", format!("{name}: {error}"))],
            ..Read::default()
        };
    }
    let mut builder = Builder {
        name,
        events: events.0,
        next: 0,
        lines: split_lines(text),
        anchors: HashMap::new(),
        duplicates: Vec::new(),
        nodes: Vec::new(),
        quoted: Vec::new(),
        positions: HashMap::new(),
        too_deep: false,
    };
    let mut documents = Vec::new();
    while builder.next < builder.events.len() {
        match builder.events[builder.next].0 {
            Event::DocumentStart => {
                builder.next += 1;
                let value = builder.node(&mut Vec::new(), false, 0);
                documents.push(value.map(|(value, _)| value));
            }
            _ => builder.next += 1,
        }
    }
    let mut violations = Vec::new();
    if builder.too_deep {
        violations.push((
            "yaml-parse",
            format!("{name}: nested deeper than {MAX_DEPTH} levels"),
        ));
        return Read {
            violations,
            ..Read::default()
        };
    }
    if documents.len() > 1 {
        violations.push((
            "yaml-marker",
            format!("{name}: {} documents", documents.len()),
        ));
    }
    let value = match documents.into_iter().next().flatten() {
        Some(value @ Json::Object(_)) => Some(value),
        _ => {
            violations.push((
                "yaml-parse",
                format!("{name}: the top level is not a mapping"),
            ));
            None
        }
    };
    violations.append(&mut builder.duplicates);
    violations.append(&mut builder.nodes);
    let quoted = std::mem::take(&mut builder.quoted);
    violations.extend(scan_raw(&builder.lines, &quoted, name));
    Read {
        value,
        violations,
        positions: builder.positions,
    }
}

/// The lines of `text` as the reader counts them, each as its characters.
fn split_lines(text: &str) -> Vec<Vec<char>> {
    let mut lines = vec![Vec::new()];
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(Vec::new());
            }
            '\n' => lines.push(Vec::new()),
            _ => {
                if let Some(line) = lines.last_mut() {
                    line.push(c);
                }
            }
        }
    }
    lines
}

/// The marked events of a stream.
#[derive(Default)]
struct Events(Vec<(Event, Marker)>);

impl MarkedEventReceiver for Events {
    fn on_event(&mut self, event: Event, mark: Marker) {
        self.0.push((event, mark));
    }
}

/// A quoted scalar for the raw scan: its 1-based line and column, its quote and its position.
struct Quoted {
    line: usize,
    column: usize,
    quote: char,
}

/// Builds the value tree from the events and checks each node.
struct Builder<'a> {
    name: &'a str,
    events: Vec<(Event, Marker)>,
    next: usize,
    lines: Vec<Vec<char>>,
    anchors: HashMap<usize, Json>,
    duplicates: Vec<(&'static str, String)>,
    nodes: Vec<(&'static str, String)>,
    quoted: Vec<Quoted>,
    positions: HashMap<JsonPath, String>,
    too_deep: bool,
}

/// `!!suffix` for a core tag, `handle` and `suffix` joined for any other.
fn tag_name(tag: &Tag) -> String {
    if tag.handle == CORE_HANDLE {
        format!("!!{}", tag.suffix)
    } else {
        format!("{}{}", tag.handle, tag.suffix)
    }
}

impl Builder<'_> {
    /// `<name>:<line>:<column>` of a mark.
    fn at(&self, mark: &Marker) -> String {
        format!("{}:{}:{}", self.name, mark.line(), mark.col() + 1)
    }

    fn line(&self, number: usize) -> &[char] {
        number
            .checked_sub(1)
            .and_then(|index| self.lines.get(index))
            .map_or(&[], Vec::as_slice)
    }

    /// The anchor's name written before the node at `mark`, when the line shows one.
    fn anchor_name(&self, mark: &Marker) -> Option<String> {
        let line = self.line(mark.line());
        let before: String = line.iter().take(mark.col()).collect();
        ANCHOR_BEFORE
            .captures(&before)
            .and_then(|caps| caps.get(1))
            .map(|name| name.as_str().to_owned())
    }

    fn hit(&mut self, rule: &'static str, mark: &Marker, what: &str) {
        let at = self.at(mark);
        self.nodes.push((rule, format!("{at}: {what}")));
    }

    /// The checks every node takes: an anchor and an explicit tag.
    fn common(&mut self, mark: &Marker, anchor: usize, tag: Option<&Tag>) {
        if anchor != 0 {
            let what = match self.anchor_name(mark) {
                Some(name) => format!("an anchor {}", repr_str(&name)),
                None => "an anchor".to_owned(),
            };
            self.hit("yaml-anchor-alias", mark, &what);
        }
        if let Some(tag) = tag {
            let what = format!("an explicit tag {}", tag_name(tag));
            self.hit("yaml-tag", mark, &what);
        }
    }

    /// The node at the next event, with the position of its value; `None` at the end of the
    /// events or past the depth limit. `path` is the node's path, which a key does not have.
    fn node(&mut self, path: &mut JsonPath, is_key: bool, depth: usize) -> Option<(Json, Marker)> {
        if depth > MAX_DEPTH {
            self.too_deep = true;
            return None;
        }
        let (event, mark) = self.events.get(self.next).cloned()?;
        self.next += 1;
        let (value, position) = match event {
            Event::Alias(id) => {
                let line = self.line(mark.line());
                let at: String = line.iter().skip(mark.col()).collect();
                let what = match ALIAS_AT.captures(&at).and_then(|caps| caps.get(1)) {
                    Some(name) => format!("an alias {}", repr_str(name.as_str())),
                    None => "an alias".to_owned(),
                };
                self.hit("yaml-anchor-alias", &mark, &what);
                (self.anchors.get(&id).cloned().unwrap_or(Json::Null), mark)
            }
            Event::Scalar(text, style, anchor, tag) => {
                let value = self.scalar(&text, style, tag.as_ref(), &mark, is_key);
                self.common(&mark, anchor, tag.as_ref());
                if anchor != 0 {
                    self.anchors.insert(anchor, value.clone());
                }
                (value, mark)
            }
            Event::SequenceStart(anchor, tag) => {
                self.common(&mark, anchor, tag.as_ref());
                self.collection_tag(tag.as_ref(), &mark, "!!seq");
                let mut items = Vec::new();
                loop {
                    match self.events.get(self.next).map(|(event, _)| event) {
                        None => break,
                        Some(Event::SequenceEnd) => {
                            self.next += 1;
                            break;
                        }
                        Some(_) => {
                            path.push(Part::Index(items.len()));
                            let item = self.node(path, false, depth + 1);
                            path.pop();
                            match item {
                                Some((item, _)) => items.push(item),
                                None => break,
                            }
                        }
                    }
                }
                let value = Json::Array(items);
                if anchor != 0 {
                    self.anchors.insert(anchor, value.clone());
                }
                (value, mark)
            }
            Event::MappingStart(anchor, tag) => {
                self.common(&mark, anchor, tag.as_ref());
                self.collection_tag(tag.as_ref(), &mark, "!!map");
                let mut entries: Vec<(String, Json)> = Vec::new();
                let mut merged: Vec<(String, Json)> = Vec::new();
                let mut seen = HashSet::new();
                let mut first_key = None;
                loop {
                    match self.events.get(self.next).map(|(event, _)| event) {
                        None => break,
                        Some(Event::MappingEnd) => {
                            self.next += 1;
                            break;
                        }
                        Some(next) => {
                            let is_merge = matches!(
                                next,
                                Event::Scalar(text, TScalarStyle::Plain, _, None) if text == "<<"
                            );
                            let Some((key, key_mark)) = self.key(depth + 1) else {
                                break;
                            };
                            first_key.get_or_insert(key_mark);
                            path.push(Part::Key(key.clone()));
                            let item = self.node(path, false, depth + 1);
                            path.pop();
                            let Some((item, _)) = item else {
                                break;
                            };
                            if !seen.insert(key.clone()) {
                                let at = self.at(&key_mark);
                                self.duplicates.push((
                                    "yaml-duplicate-key",
                                    format!("{at}: duplicate key {}", repr_str(&key)),
                                ));
                            }
                            if is_merge {
                                // as yq merges: the merged mappings' keys, an earlier one first,
                                // under the mapping's own keys
                                let sources = match item {
                                    Json::Array(items) => items,
                                    other => vec![other],
                                };
                                for source in sources {
                                    if let Json::Object(pairs) = source {
                                        for (name, value) in pairs {
                                            if !merged.iter().any(|(seen, _)| *seen == name) {
                                                merged.push((name, value));
                                            }
                                        }
                                    }
                                }
                            } else if let Some(entry) =
                                entries.iter_mut().find(|(name, _)| *name == key)
                            {
                                entry.1 = item;
                            } else {
                                entries.push((key, item));
                            }
                        }
                    }
                }
                for (name, value) in merged {
                    if !entries.iter().any(|(seen, _)| *seen == name) {
                        entries.push((name, value));
                    }
                }
                let value = Json::Object(entries);
                if anchor != 0 {
                    self.anchors.insert(anchor, value.clone());
                }
                (value, first_key.unwrap_or(mark))
            }
            _ => return None,
        };
        if !is_key {
            let at = format!("{}:{}", position.line(), position.col() + 1);
            self.positions.entry(path.clone()).or_insert(at);
        }
        Some((value, position))
    }

    /// A mapping key: its text and mark. A key that is not a scalar is a `yaml-parse` violation,
    /// and keyed by its JSON text.
    fn key(&mut self, depth: usize) -> Option<(String, Marker)> {
        let (value, mark) = self.node(&mut Vec::new(), true, depth)?;
        let text = match value {
            Json::String(text) => text,
            Json::Null => "null".to_owned(),
            Json::Bool(_) | Json::Int(_) | Json::UInt(_) | Json::Float(_) => super::text_of(&value),
            other => {
                let at = self.at(&mark);
                self.nodes
                    .push(("yaml-parse", format!("{at}: a key that is not a scalar")));
                crate::json::dumps(&other, crate::json::Style::LINE)
            }
        };
        Some((text, mark))
    }

    /// An explicit tag on a collection other than its own is an unknown tag.
    fn collection_tag(&mut self, tag: Option<&Tag>, mark: &Marker, own: &str) {
        if let Some(tag) = tag {
            let name = tag_name(tag);
            if name != own {
                self.hit("yaml-tag", mark, &format!("a tag {name}"));
            }
        }
    }

    /// Resolves a scalar, applies the scalar rules and queues a quoted one for the raw scan.
    fn scalar(
        &mut self,
        text: &str,
        style: TScalarStyle,
        tag: Option<&Tag>,
        mark: &Marker,
        is_key: bool,
    ) -> Json {
        let quote = match style {
            TScalarStyle::SingleQuoted => Some('\''),
            TScalarStyle::DoubleQuoted => Some('"'),
            _ => None,
        };
        if let Some(quote) = quote {
            self.quoted.push(Quoted {
                line: mark.line(),
                column: mark.col() + 1,
                quote,
            });
        }
        let plain = style == TScalarStyle::Plain;
        let (resolved, value) = match tag.map(tag_name) {
            Some(name) => (name.clone(), tagged_value(&name, text, plain)),
            None if plain && is_key && text == "<<" => ("!!merge".to_owned(), text_json(text)),
            None if plain => resolve_plain(text),
            None => ("!!str".to_owned(), text_json(text)),
        };
        let raw = repr_str(text);
        match resolved.as_str() {
            "!!merge" => self.hit("yaml-merge-key", mark, "a merge key"),
            "!!null" | "!!float" => {
                let what = format!("a {} {raw}", &resolved[2..]);
                self.hit("yaml-float-null", mark, &what);
            }
            "!!timestamp" => {
                self.hit(
                    "yaml-unquoted-string",
                    mark,
                    &format!("an unquoted timestamp {raw}"),
                );
            }
            name if !KNOWN_TAGS.contains(&name) => {
                self.hit("yaml-tag", mark, &format!("a tag {name}"));
            }
            _ => {}
        }
        if tag.is_none() {
            match style {
                TScalarStyle::Literal => {
                    self.hit("yaml-block-scalar", mark, "a literal block scalar")
                }
                TScalarStyle::Folded => {
                    self.hit("yaml-block-scalar", mark, "a folded block scalar")
                }
                TScalarStyle::Plain if resolved == "!!str" && !is_key => {
                    self.hit(
                        "yaml-unquoted-string",
                        mark,
                        &format!("an unquoted string {raw}"),
                    );
                }
                _ => {}
            }
            if plain && resolved == "!!int" && !is_plain_integer(text) {
                self.hit("yaml-integer", mark, &format!("an integer written {raw}"));
            }
            if plain && resolved == "!!bool" && text != "true" && text != "false" {
                self.hit("yaml-boolean", mark, &format!("a boolean written {raw}"));
            }
        }
        value
    }
}

/// Whether `text` is an integer as the README writes one: plain decimal within ±2147483647.
pub(super) fn is_plain_integer(text: &str) -> bool {
    INTEGER.is_match(text)
        && text
            .parse::<i64>()
            .is_ok_and(|number| number.abs() <= INT_LIMIT)
}

fn text_json(text: &str) -> Json {
    Json::String(text.to_owned())
}

/// The tag and value of a plain scalar, by its form.
fn resolve_plain(text: &str) -> (String, Json) {
    let (tag, value) = match text {
        "" | "~" | "null" | "Null" | "NULL" => ("!!null", Json::Null),
        "true" | "True" | "TRUE" => ("!!bool", Json::Bool(true)),
        "false" | "False" | "FALSE" => ("!!bool", Json::Bool(false)),
        _ if ANY_INTEGER.is_match(text) => ("!!int", integer_value(text)),
        _ if FLOAT.is_match(text) => ("!!float", float_value(text)),
        _ if TIMESTAMP.is_match(text) => ("!!timestamp", text_json(text)),
        _ => ("!!str", text_json(text)),
    };
    (tag.to_owned(), value)
}

/// The value of a scalar with the explicit tag `name`.
fn tagged_value(name: &str, text: &str, plain: bool) -> Json {
    match name {
        "!!str" => text_json(text),
        "!!int" if ANY_INTEGER.is_match(text) => integer_value(text),
        "!!float" if FLOAT.is_match(text) || ANY_INTEGER.is_match(text) => float_value(text),
        "!!bool" => match text {
            "true" | "True" | "TRUE" => Json::Bool(true),
            "false" | "False" | "FALSE" => Json::Bool(false),
            _ => text_json(text),
        },
        "!!null" => Json::Null,
        _ if plain => resolve_plain(text).1,
        _ => text_json(text),
    }
}

/// An integer's value; one beyond `i64` is kept as its text.
fn integer_value(text: &str) -> Json {
    let cleaned: String = text.chars().filter(|c| *c != '_').collect();
    let (negative, digits) = match cleaned.as_bytes().first() {
        Some(b'-') => (true, &cleaned[1..]),
        Some(b'+') => (false, &cleaned[1..]),
        _ => (false, cleaned.as_str()),
    };
    let (radix, digits) = match digits.get(..2) {
        Some("0x") => (16, &digits[2..]),
        Some("0o") => (8, &digits[2..]),
        Some("0b") => (2, &digits[2..]),
        _ => (10, digits),
    };
    match i64::from_str_radix(digits, radix) {
        Ok(number) if negative => Json::Int(-number),
        Ok(number) => Json::Int(number),
        Err(_) => text_json(text),
    }
}

/// A float's value; one the standard parser refuses is kept as its text.
fn float_value(text: &str) -> Json {
    let cleaned: String = text.chars().filter(|c| *c != '_').collect();
    let lower = cleaned.to_ascii_lowercase();
    let value = match lower.trim_start_matches('+') {
        ".inf" => Some(f64::INFINITY),
        "-.inf" => Some(f64::NEG_INFINITY),
        ".nan" => Some(f64::NAN),
        other => other.parse::<f64>().ok(),
    };
    value.map_or_else(|| text_json(text), Json::Float)
}

/// The characters that end a line for a quoted string, besides those [`split_lines`] splits at:
/// NEL, LINE SEPARATOR and PARAGRAPH SEPARATOR, which yq counts as line breaks.
const UNICODE_BREAKS: [char; 3] = ['\u{85}', '\u{2028}', '\u{2029}'];

/// The end of the quoted string that opens at `start` of `line`, if it ends on the line, and its
/// escapes other than `\\` and `\"`. A character of [`UNICODE_BREAKS`] ends the line, so a
/// string holding one does not end on it.
fn quoted_end(line: &[char], start: usize, quote: char) -> (Option<usize>, Vec<String>) {
    let mut escapes = Vec::new();
    let mut i = start + 1;
    while i < line.len() {
        let c = line[i];
        if UNICODE_BREAKS.contains(&c) {
            return (None, escapes);
        }
        if quote == '"' && c == '\\' {
            if line
                .get(i + 1)
                .is_some_and(|next| UNICODE_BREAKS.contains(next))
            {
                // the backslash ends the line, as a backslash before a line break does
                escapes.push("\\".to_owned());
                return (None, escapes);
            }
            match line.get(i + 1) {
                Some('\\' | '"') => {}
                next => escapes.push(std::iter::once('\\').chain(next.copied()).collect()),
            }
            i += 2;
        } else if c == quote {
            if quote == '\'' && line.get(i + 1) == Some(&'\'') {
                i += 2;
                continue;
            }
            return (Some(i), escapes);
        } else {
            i += 1;
        }
    }
    (None, escapes)
}

/// The raw-text rules: each quoted string's quote, escapes and end, and on each line a document
/// marker or a `<<` key outside quoted strings and comments.
fn scan_raw(lines: &[Vec<char>], quoted: &[Quoted], name: &str) -> Vec<(&'static str, String)> {
    let mut violations = Vec::new();
    let mut spans: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    for node in quoted {
        let at = format!("{name}:{}:{}", node.line, node.column);
        let source = node
            .line
            .checked_sub(1)
            .and_then(|index| lines.get(index))
            .map_or(&[][..], Vec::as_slice);
        let start = node.column - 1;
        if source.get(start) != Some(&node.quote) {
            violations.push((
                "yaml-parse",
                format!("{at}: a quoted string whose text has no quote at its position"),
            ));
            continue;
        }
        let (end, escapes) = quoted_end(source, start, node.quote);
        for escape in escapes {
            violations.push((
                "yaml-escape",
                format!("{at}: the escape {}", repr_str(&escape)),
            ));
        }
        let end = match end {
            Some(end) => end,
            None => {
                violations.push((
                    "yaml-multiline-string",
                    format!("{at}: the string does not end on its line"),
                ));
                source.len().saturating_sub(1)
            }
        };
        spans.entry(node.line).or_default().push((start, end + 1));
    }
    for (index, source) in lines.iter().enumerate() {
        let number = index + 1;
        let text: String = source.iter().collect();
        if MARKER.is_match(&text) {
            violations.push((
                "yaml-marker",
                format!("{name}:{number}: a document marker line"),
            ));
        }
        let mut masked = source.clone();
        for (start, end) in spans.get(&number).map_or(&[][..], Vec::as_slice) {
            for c in masked.iter_mut().take(*end).skip(*start) {
                *c = '_';
            }
        }
        let code: String = masked.into_iter().collect();
        let code = match COMMENT.find(&code) {
            Some(cut) => &code[..cut.start()],
            None => code.as_str(),
        };
        if MERGE.is_match(code) {
            violations.push(("yaml-merge-key", format!("{name}:{number}: a merge key")));
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Vec<&'static str> {
        read(text, "pack.yaml")
            .violations
            .into_iter()
            .map(|(rule, _)| rule)
            .collect()
    }

    #[test]
    fn a_clean_mapping_reads_with_positions() {
        let read = read("# c\nid: \"x\"\nn: 3\nm:\n  b: true\n", "pack.yaml");
        assert!(read.violations.is_empty(), "{:?}", read.violations);
        assert_eq!(
            read.value,
            Some(Json::Object(vec![
                ("id".into(), Json::String("x".into())),
                ("n".into(), Json::Int(3)),
                (
                    "m".into(),
                    Json::Object(vec![("b".into(), Json::Bool(true))])
                ),
            ]))
        );
        assert_eq!(read.positions[&vec![]], "2:1");
        assert_eq!(read.positions[&vec![Part::Key("id".into())]], "2:5");
        assert_eq!(read.positions[&vec![Part::Key("m".into())]], "5:3");
    }

    #[test]
    fn each_forbidden_form_names_its_rule() {
        assert_eq!(rules("a: 1\na: 2\n"), ["yaml-duplicate-key"]);
        assert_eq!(
            rules("a: &x \"v\"\nb: *x\n"),
            ["yaml-anchor-alias", "yaml-anchor-alias"]
        );
        assert_eq!(rules("a: !!str \"v\"\n"), ["yaml-tag"]);
        assert_eq!(rules("a: !x \"v\"\n"), ["yaml-tag", "yaml-tag"]);
        assert_eq!(rules("a: v\n"), ["yaml-unquoted-string"]);
        assert_eq!(rules("a: 2026-11-22\n"), ["yaml-unquoted-string"]);
        assert_eq!(rules("a: |\n  v\n"), ["yaml-block-scalar"]);
        assert_eq!(rules("a: \"v\n  w\"\n"), ["yaml-multiline-string"]);
        assert_eq!(rules("a: \"v\\tw\"\n"), ["yaml-escape"]);
        for c in UNICODE_BREAKS {
            assert_eq!(
                rules(&format!("a: \"v{c}w\"\n")),
                ["yaml-multiline-string"],
                "{c:?}"
            );
            assert_eq!(
                rules(&format!("a: 'v{c}w'\n")),
                ["yaml-multiline-string"],
                "{c:?}"
            );
        }
        assert_eq!(rules("a: 01\n"), ["yaml-integer"]);
        assert_eq!(rules("a: 2147483648\n"), ["yaml-integer"]);
        assert_eq!(rules("a: True\n"), ["yaml-boolean"]);
        assert_eq!(rules("a: 1.5\n"), ["yaml-float-null"]);
        assert_eq!(rules("a: null\n"), ["yaml-float-null"]);
        assert!(rules("a: {<<: {}}\n").contains(&"yaml-merge-key"));
        assert!(rules("---\na: 1\n").contains(&"yaml-marker"));
        assert_eq!(rules("- 1\n"), ["yaml-parse"]);
        assert_eq!(rules("a: [\"x\"\n"), ["yaml-parse"]);
    }

    #[test]
    fn a_merge_key_inside_a_quoted_string_or_comment_is_text() {
        assert!(rules("a: \"x, <<: b\" # <<: c\n").is_empty());
    }

    #[test]
    fn plain_integers_are_decimal_and_within_the_limit() {
        assert!(is_plain_integer("0"));
        assert!(is_plain_integer("-2147483647"));
        assert!(!is_plain_integer("-0"));
        assert!(!is_plain_integer("2147483648"));
        assert!(!is_plain_integer("+1"));
    }
}
