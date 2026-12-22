//! YAML to JSON, resolved as yq v4.45.1 resolves it.
//!
//! yq reads YAML with yaml.v3, which tags each plain scalar by its form, and then marshals each
//! tagged scalar to JSON by its own rules. Both steps are reproduced here, so a document yq
//! converts gives the same JSON value. Constructs whose yq result is surprising (merge keys,
//! complex keys, custom tags, several documents) are rejected instead, as are documents with
//! duplicate keys, which yq emits twice.

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Map, Number, Value};
use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};

use crate::{Error, Path};

/// The handle yaml-rust2 resolves `!!` to.
const CORE_HANDLE: &str = "tag:yaml.org,2002:";

/// The most nodes a document may hold once its aliases are expanded. A config holds a few
/// hundred; the bound stops a document whose nested aliases grow exponentially ("billion laughs")
/// before it exhausts memory, as yaml.v3's "excessive aliasing" check does.
const MAX_NODES: usize = 100_000;

/// The most mappings and lists a document may nest, an alias counting as the collections it
/// expands to. The deepest YAML file of this repository nests 12; the pipeline loader holds one
/// entry to 110 levels below its document's three, and everything below this bound stays under
/// the 128 levels the JSON reader of a compiled program takes. The bound keeps the reading of a
/// document, and every walk over the value it gives, from running out of stack.
const MAX_NESTING: usize = 120;

/// The most bytes of text a document may repeat beyond what is written: the keys, scalars and
/// tags an alias repeats, and the text of every node's tag, whose handle holds the `%TAG` prefix
/// the parser copies into each node that uses it. A count of exactly this many is allowed.
const MAX_REPEATED_TEXT: usize = 10_000_000;

/// Parse one YAML document into the JSON value `yq -p=yaml -o=json .` gives for it.
///
/// Rejected, with the key path where there is one: YAML syntax errors, zero or several documents,
/// duplicate keys, `<<` merge keys, keys that are not scalars, tags other than `!!str`, `!!map`
/// and `!!seq`, scalars yq cannot marshal (`.inf`, `.nan`, `0b…`, integers beyond i64),
/// documents of more than [`MAX_NODES`] nodes once their aliases are expanded, documents that
/// nest more than [`MAX_NESTING`] mappings and lists, and documents whose aliases and tags repeat
/// more than [`MAX_REPEATED_TEXT`] bytes of text. The first error of the reader is given, before
/// a syntax error later in the text.
pub fn parse_yaml(text: &str) -> Result<Value, Error> {
    let mut builder = Builder::default();
    let mut parser = Parser::new_from_str(text);
    loop {
        let (event, mark) = parser
            .next_token()
            .map_err(|error| Error::yaml(&Path::root(), error.to_string()))?;
        if event == Event::StreamEnd {
            break;
        }
        builder.on_event(event, mark);
        if let Some(error) = builder.error.take() {
            return Err(error);
        }
    }
    let mut documents = builder.documents.into_iter();
    let (Some(document), None) = (documents.next(), documents.next()) else {
        let message = if builder.count == 0 {
            "the input has no YAML document"
        } else {
            "the input has more than one YAML document"
        };
        return Err(Error::yaml(&Path::root(), message));
    };
    to_value(&document.node, &Path::root())
}

/// A YAML node, with the place it starts. A finished node is shared, by its parent and by its
/// anchor, so an anchored node is never copied.
#[derive(Debug)]
enum Node {
    Scalar {
        value: String,
        style: TScalarStyle,
        tag: Option<Tag>,
        mark: Marker,
    },
    Sequence {
        items: Vec<Rc<Node>>,
        tag: Option<Tag>,
        mark: Marker,
    },
    Mapping {
        entries: Vec<(Rc<Node>, Rc<Node>)>,
        tag: Option<Tag>,
        mark: Marker,
    },
}

impl Node {
    fn mark(&self) -> Marker {
        match self {
            Node::Scalar { mark, .. }
            | Node::Sequence { mark, .. }
            | Node::Mapping { mark, .. } => *mark,
        }
    }
}

/// What a subtree holds: its nodes, how many collections it nests, and the text an alias of it
/// repeats, its scalars and its tags.
#[derive(Debug, Clone, Copy, Default)]
struct Measure {
    nodes: usize,
    height: usize,
    text: usize,
}

impl Measure {
    /// Adds `child` to the measure of the collection that holds it.
    fn add(&mut self, child: Measure) {
        self.nodes = self.nodes.saturating_add(child.nodes);
        self.height = self.height.max(child.height + 1);
        self.text = self.text.saturating_add(child.text);
    }
}

/// A finished node and its measure.
#[derive(Debug, Clone)]
struct Built {
    node: Rc<Node>,
    measure: Measure,
}

/// The text of `tag`: its handle, which holds the `%TAG` prefix, and its suffix.
fn tag_len(tag: &Option<Tag>) -> usize {
    tag.as_ref()
        .map_or(0, |tag| tag.handle.len().saturating_add(tag.suffix.len()))
}

/// A collection being built, with its anchor and the measure of what it holds so far.
struct Open {
    mapping: bool,
    anchor: usize,
    items: Vec<Rc<Node>>,
    tag: Option<Tag>,
    mark: Marker,
    measure: Measure,
}

/// Builds nodes from parser events.
#[derive(Default)]
struct Builder {
    stack: Vec<Open>,
    anchors: HashMap<usize, Built>,
    documents: Vec<Built>,
    count: usize,
    /// The nodes built so far, each alias counting as the nodes it expands to.
    nodes: usize,
    /// The text repeated so far: the text of each alias's node and of every tag.
    repeated: usize,
    error: Option<Error>,
}

impl Builder {
    fn fail(&mut self, message: &str, mark: Marker) -> bool {
        self.error = Some(Error::yaml(&Path::root(), at(message, mark)));
        false
    }

    /// Counts `added` nodes and `text` repeated bytes, and fails once the document holds more
    /// than [`MAX_NODES`] nodes or repeats more than [`MAX_REPEATED_TEXT`] bytes.
    fn grow(&mut self, added: usize, text: usize, mark: Marker) -> bool {
        self.nodes = self.nodes.saturating_add(added);
        if self.nodes > MAX_NODES {
            let message = format!("the document expands to more than {MAX_NODES} nodes");
            return self.fail(&message, mark);
        }
        self.repeated = self.repeated.saturating_add(text);
        if self.repeated > MAX_REPEATED_TEXT {
            let message = format!(
                "the document repeats more than {MAX_REPEATED_TEXT} bytes of text through \
                 aliases and tags"
            );
            return self.fail(&message, mark);
        }
        true
    }

    /// Fails when `height` more levels of collections below the open ones pass [`MAX_NESTING`].
    fn nest(&mut self, height: usize, mark: Marker) -> bool {
        if self.stack.len().saturating_add(height) > MAX_NESTING {
            let message = format!("the document nests more than {MAX_NESTING} mappings and lists");
            return self.fail(&message, mark);
        }
        true
    }

    fn finish(&mut self, anchor: usize, built: Built) {
        if anchor != 0 {
            self.anchors.insert(anchor, built.clone());
        }
        match self.stack.last_mut() {
            Some(open) => {
                open.measure.add(built.measure);
                open.items.push(built.node);
            }
            None => self.documents.push(built),
        }
    }

    fn open(&mut self, mapping: bool, anchor: usize, tag: Option<Tag>, mark: Marker) {
        let text = tag_len(&tag);
        if !self.nest(1, mark) || !self.grow(1, text, mark) {
            return;
        }
        self.stack.push(Open {
            mapping,
            anchor,
            items: Vec::new(),
            tag,
            mark,
            measure: Measure {
                nodes: 1,
                height: 1,
                text,
            },
        });
    }

    fn on_event(&mut self, event: Event, mark: Marker) {
        match event {
            Event::DocumentStart => self.count += 1,
            Event::Scalar(value, style, anchor, tag) => {
                let text = tag_len(&tag);
                if !self.grow(1, text, mark) {
                    return;
                }
                let measure = Measure {
                    nodes: 1,
                    height: 0,
                    text: text.saturating_add(value.len()),
                };
                let node = Rc::new(Node::Scalar {
                    value,
                    style,
                    tag,
                    mark,
                });
                self.finish(anchor, Built { node, measure });
            }
            Event::Alias(anchor) => match self.anchors.get(&anchor).cloned() {
                Some(built) => {
                    // Counted before it is added, so an oversized expansion is never kept.
                    let Measure {
                        nodes,
                        height,
                        text,
                    } = built.measure;
                    if self.nest(height, mark) && self.grow(nodes, text, mark) {
                        self.finish(0, built);
                    }
                }
                None => {
                    self.fail("unknown alias", mark);
                }
            },
            Event::SequenceStart(anchor, tag) => self.open(false, anchor, tag, mark),
            Event::MappingStart(anchor, tag) => self.open(true, anchor, tag, mark),
            Event::SequenceEnd | Event::MappingEnd => match self.stack.pop() {
                Some(Open {
                    mapping,
                    anchor,
                    items,
                    tag,
                    mark,
                    measure,
                }) => {
                    let node = if mapping {
                        let mut entries = Vec::with_capacity(items.len() / 2);
                        let mut items = items.into_iter();
                        while let (Some(key), Some(value)) = (items.next(), items.next()) {
                            entries.push((key, value));
                        }
                        Node::Mapping { entries, tag, mark }
                    } else {
                        Node::Sequence { items, tag, mark }
                    };
                    let node = Rc::new(node);
                    self.finish(anchor, Built { node, measure });
                }
                None => {
                    self.fail("unbalanced events", mark);
                }
            },
            Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => {}
        }
    }
}

/// `message (line L, column C)`.
fn at(message: &str, mark: Marker) -> String {
    format!(
        "{message} (line {}, column {})",
        mark.line(),
        mark.col() + 1
    )
}

/// Whether `tag` is absent or is the core tag `!!<suffix>`.
fn tag_allows(tag: &Option<Tag>, suffix: &str) -> bool {
    match tag {
        None => true,
        Some(tag) => tag.handle == CORE_HANDLE && tag.suffix == suffix,
    }
}

fn tag_text(tag: &Option<Tag>) -> String {
    match tag {
        Some(tag) if tag.handle == CORE_HANDLE => format!("!!{}", tag.suffix),
        Some(tag) => format!("{}{}", tag.handle, tag.suffix),
        None => String::new(),
    }
}

fn to_value(node: &Node, path: &Path) -> Result<Value, Error> {
    match node {
        Node::Scalar {
            value,
            style,
            tag,
            mark,
        } => {
            if !tag_allows(tag, "str") {
                let message = format!("the tag {} is not supported", tag_text(tag));
                return Err(Error::yaml(path, at(&message, *mark)));
            }
            if tag.is_some() || *style != TScalarStyle::Plain {
                return Ok(Value::String(value.clone()));
            }
            resolve_plain(value).map_err(|message| Error::yaml(path, at(&message, *mark)))
        }
        Node::Sequence { items, tag, mark } => {
            if !tag_allows(tag, "seq") {
                let message = format!("the tag {} is not supported on a sequence", tag_text(tag));
                return Err(Error::yaml(path, at(&message, *mark)));
            }
            let values = items
                .iter()
                .enumerate()
                .map(|(index, item)| to_value(item, &path.index(index)))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(values))
        }
        Node::Mapping { entries, tag, mark } => {
            if !tag_allows(tag, "map") {
                let message = format!("the tag {} is not supported on a mapping", tag_text(tag));
                return Err(Error::yaml(path, at(&message, *mark)));
            }
            let mut map = Map::new();
            for (key, value) in entries {
                let name = key_text(key, path)?;
                let key_path = path.key(&name);
                if map.contains_key(&name) {
                    return Err(Error::yaml(&key_path, at("duplicate key", key.mark())));
                }
                let value = to_value(value, &key_path)?;
                map.insert(name, value);
            }
            Ok(Value::Object(map))
        }
    }
}

/// The JSON key yq gives a mapping key: the scalar's text as written.
fn key_text(key: &Node, path: &Path) -> Result<String, Error> {
    match key {
        Node::Scalar {
            value,
            style,
            tag,
            mark,
        } => {
            if !tag_allows(tag, "str") {
                let message = format!("the tag {} is not supported on a key", tag_text(tag));
                return Err(Error::yaml(&path.key(value), at(&message, *mark)));
            }
            if *style == TScalarStyle::Plain && tag.is_none() && value == "<<" {
                return Err(Error::yaml(
                    &path.key(value),
                    at("merge keys are not supported", *mark),
                ));
            }
            Ok(value.clone())
        }
        Node::Sequence { mark, .. } | Node::Mapping { mark, .. } => Err(Error::yaml(
            path,
            at("a mapping key must be a scalar", *mark),
        )),
    }
}

/// The JSON value of a plain, untagged scalar, or why yq cannot marshal it.
///
/// This is yaml.v3's `resolve` for the tag, followed by yq's marshalling of that tag.
fn resolve_plain(text: &str) -> Result<Value, String> {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Ok(Value::Null),
        "true" | "True" | "TRUE" => return Ok(Value::Bool(true)),
        "false" | "False" | "FALSE" => return Ok(Value::Bool(false)),
        ".nan" | ".NaN" | ".NAN" | ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF"
        | "-.inf" | "-.Inf" | "-.INF" => {
            return Err(format!(
                "{text} is not a finite number, which JSON cannot hold"
            ));
        }
        _ => {}
    }
    match text.as_bytes()[0] {
        b'.' => {
            // yaml.v3 tries Go's ParseFloat on the text as written.
            let plain = text.replace('_', "");
            if underscores_ok(text)
                && float_form(&plain)
                && let Some(float) = finite(&plain)
            {
                return Ok(float_value(float));
            }
            Ok(Value::String(text.to_owned()))
        }
        b'0'..=b'9' | b'+' | b'-' => {
            let plain = text.replace('_', "");
            if go_int_base0(&plain) {
                return marshal_int(&plain).ok_or_else(|| {
                    format!("{text} does not convert: yq reads it as an integer it cannot marshal")
                });
            }
            if float_form(&plain)
                && let Some(float) = finite(&plain)
            {
                // yq parses the text as written, where Go allows `_` only between digits.
                if !underscores_ok(text) {
                    return Err(format!(
                        "{text} does not convert: yq cannot parse the float"
                    ));
                }
                return Ok(float_value(float));
            }
            Ok(Value::String(text.to_owned()))
        }
        _ => Ok(Value::String(text.to_owned())),
    }
}

/// Whether Go's `strconv.ParseInt(s, 0, 64)` or `ParseUint(s, 0, 64)` accepts `s`: an optional
/// sign (signed only), then `0x`, `0o` or `0b` digits, a leading-zero octal, or decimal digits.
fn go_int_base0(s: &str) -> bool {
    let (negative, unsigned) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let lower = unsigned.to_ascii_lowercase();
    let (digits, radix) = if let Some(rest) = lower.strip_prefix("0x") {
        (rest, 16)
    } else if let Some(rest) = lower.strip_prefix("0o") {
        (rest, 8)
    } else if let Some(rest) = lower.strip_prefix("0b") {
        (rest, 2)
    } else if lower.len() > 1 && lower.starts_with('0') {
        (&lower[1..], 8)
    } else {
        (lower.as_str(), 10)
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return false;
    }
    let Ok(magnitude) = u64::from_str_radix(digits, radix) else {
        return false;
    };
    if negative {
        magnitude <= i64::MIN.unsigned_abs()
    } else {
        // ParseInt takes up to i64::MAX; ParseUint, without a sign, up to u64::MAX.
        s.as_bytes()[0] != b'+' || magnitude <= i64::MAX as u64
    }
}

/// yq's marshalling of an `!!int`: `0x` hexadecimal, `0o` octal, and anything else decimal, each
/// within i64. `s` has its underscores removed.
fn marshal_int(s: &str) -> Option<Value> {
    let number = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()?
    } else if let Some(octal) = s.strip_prefix("0o") {
        i64::from_str_radix(octal, 8).ok()?
    } else {
        s.parse::<i64>().ok()?
    };
    Some(Value::from(number))
}

/// yaml.v3's float form: `[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?`.
fn float_form(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > start
    };
    if matches!(bytes.first(), Some(b'-' | b'+')) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if !digits(&mut i) {
            return false;
        }
    } else {
        if !digits(&mut i) {
            return false;
        }
        if bytes.get(i) == Some(&b'.') {
            i += 1;
            digits(&mut i);
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'-' | b'+')) {
            i += 1;
        }
        if !digits(&mut i) {
            return false;
        }
    }
    i == bytes.len()
}

/// Go's `underscoreOK` for a decimal number: each `_` sits between two digits.
fn underscores_ok(s: &str) -> bool {
    let bytes = s.as_bytes();
    let start = usize::from(matches!(bytes.first(), Some(b'-' | b'+')));
    let mut previous = b'^';
    for &byte in &bytes[start..] {
        let class = if byte.is_ascii_digit() {
            b'0'
        } else if byte == b'_' {
            if previous != b'0' {
                return false;
            }
            b'_'
        } else if previous == b'_' {
            return false;
        } else {
            b'!'
        };
        previous = class;
    }
    previous != b'_'
}

/// The float `s` reads as, when it is within f64's range (Go's ParseFloat fails beyond it).
fn finite(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|float| float.is_finite())
}

/// The JSON value of a float as yq writes it and a JSON reader reads it back: Go writes a whole
/// float below 1e21 without a fraction or exponent, so it reads back as an integer (`-0` as 0).
fn float_value(float: f64) -> Value {
    if float.fract() == 0.0 && float.abs() < 1e21 {
        let whole = float + 0.0;
        if let Ok(value) = serde_json::from_str::<Value>(&format!("{whole}")) {
            return value;
        }
    }
    Number::from_f64(float).map_or(Value::Null, Value::Number)
}

#[cfg(test)]
mod tests {
    use super::{
        Builder, MAX_NESTING, MAX_NODES, MAX_REPEATED_TEXT, Node, float_form, go_int_base0,
        parse_yaml, resolve_plain, underscores_ok,
    };
    use serde_json::{Value, json};
    use std::rc::Rc;
    use yaml_rust2::parser::{Event, Parser};

    /// Whether `text` is refused for nesting too deep.
    fn too_deep(text: &str) -> bool {
        parse_yaml(text).is_err_and(|error| {
            error
                .to_string()
                .contains(&format!("more than {MAX_NESTING} mappings and lists"))
        })
    }

    /// Whether `text` is refused for repeating too much text.
    fn repeats_too_much(text: &str) -> Option<String> {
        let error = parse_yaml(text).err()?.to_string();
        error
            .contains(&format!("more than {MAX_REPEATED_TEXT} bytes of text"))
            .then_some(error)
    }

    /// Block sequences nested `levels` deep, each on its own line, around `x`.
    fn block_sequences(levels: usize) -> String {
        (0..levels)
            .map(|level| format!("{}-\n", "  ".repeat(level)))
            .collect::<String>()
            + &"  ".repeat(levels)
            + "x\n"
    }

    /// Block mappings nested `levels` deep, around `x`.
    fn block_mappings(levels: usize) -> String {
        (0..levels)
            .map(|level| format!("{}k:\n", "  ".repeat(level)))
            .collect::<String>()
            + &"  ".repeat(levels)
            + "x\n"
    }

    /// Flow lists nested `levels` deep, around `x`.
    fn flow_lists(levels: usize) -> String {
        "[".repeat(levels) + "x" + &"]".repeat(levels)
    }

    /// A chain of anchored flow lists, each holding an alias of the one before, `levels` deep in
    /// all.
    fn chained_aliases(levels: usize) -> String {
        let mut text = String::from("a0: &a0 [x]\n");
        for level in 1..levels {
            text.push_str(&format!("a{level}: &a{level} [*a{}]\n", level - 1));
        }
        text
    }

    /// A shape of nesting: its name, the text of a document that nests it some levels deep, and
    /// the deepest such document that parses.
    type Shape = (&'static str, fn(usize) -> String, usize);

    #[test]
    fn nesting_is_bounded() {
        // The mapping of the document is one level, so a chain under a key stands one deeper.
        let shapes: [Shape; 4] = [
            ("block sequences", block_sequences, MAX_NESTING),
            ("block mappings", block_mappings, MAX_NESTING),
            ("flow lists", flow_lists, MAX_NESTING),
            ("chained aliases", chained_aliases, MAX_NESTING - 1),
        ];
        for (what, shape, levels) in shapes {
            assert!(parse_yaml(&shape(levels)).is_ok(), "{what} at the cap");
            assert!(too_deep(&shape(levels + 1)), "{what} one past the cap");
        }
        let deep = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| too_deep(&("- ".repeat(100_000) + "x\n")))
            .unwrap()
            .join()
            .unwrap();
        assert!(deep, "100,000 levels are refused on a 2 MB stack");
    }

    #[test]
    fn text_repeated_by_aliases_is_bounded() {
        let long = "y".repeat(1_000_000);
        let aliases =
            |count: usize| format!("a: &a {long}\nb: [{}]\n", vec!["*a"; count].join(", "));
        assert!(parse_yaml(&aliases(9)).is_ok());
        assert!(
            parse_yaml(&aliases(10)).is_ok(),
            "exactly the limit is allowed"
        );
        assert!(repeats_too_much(&aliases(11)).is_some());
    }

    #[test]
    fn text_repeated_by_tags_is_bounded() {
        let prefix = "p".repeat(99_999);
        let list = |items: usize| format!("%TAG !a! {prefix}\n---\n") + &"- !a!b x\n".repeat(items);
        let error = parse_yaml(&list(100)).expect_err("the tag is not supported");
        assert!(repeats_too_much(&list(100)).is_none(), "{error}");
        assert!(error.to_string().contains("is not supported"), "{error}");
        let error = repeats_too_much(&list(200)).expect("200 items repeat too much");
        assert!(error.contains("line 103,"), "{error}");
    }

    #[test]
    fn an_anchored_node_is_shared() {
        let levels = 100;
        let mut text = String::new();
        for level in 0..levels {
            text.push_str(&format!("&a{level} ["));
        }
        text.push_str("1, 2");
        text.push_str(&"]".repeat(levels));
        let plain = (0..levels).map(|_| "[").collect::<String>() + "1, 2" + &"]".repeat(levels);
        assert_eq!(parse_yaml(&text), parse_yaml(&plain));
        assert!(parse_yaml(&text).is_ok());

        let mut builder = Builder::default();
        let mut parser = Parser::new_from_str(&text);
        loop {
            let (event, mark) = parser.next_token().unwrap();
            if event == Event::StreamEnd {
                break;
            }
            builder.on_event(event, mark);
        }
        let innermost = &builder.anchors[&levels].node;
        let parent = &builder.anchors[&(levels - 1)].node;
        let Node::Sequence { items, .. } = &**parent else {
            panic!("the parent is a list");
        };
        assert!(Rc::ptr_eq(innermost, &items[0]));
    }

    #[test]
    fn plain_scalars_resolve_as_yq() {
        let cases = [
            ("~", json!(null)),
            ("off", json!("off")),
            ("014", json!(14)),
            ("0o14", json!(12)),
            ("0x1F", json!(31)),
            ("1_000", json!(1000)),
            ("1e3", json!(1000)),
            ("1.0", json!(1)),
            ("-0", json!(0)),
            ("08", json!(8)),
            ("-1.5", json!(-1.5)),
            ("1e400", json!("1e400")),
            ("0o9", json!("0o9")),
            (".5_0", json!(0.5)),
            ("._5", json!("._5")),
        ];
        for (text, expected) in cases {
            assert_eq!(resolve_plain(text), Ok(expected), "{text}");
        }
    }

    #[test]
    fn unmarshallable_scalars_fail() {
        for text in [
            ".inf",
            ".nan",
            "0b11",
            "9223372036854775808",
            "-0x1F",
            "1__0.5",
        ] {
            assert!(resolve_plain(text).is_err(), "{text}");
        }
        assert!(matches!(
            resolve_plain("-9223372036854775809"),
            Ok(Value::Number(_))
        ));
    }

    #[test]
    fn alias_expansion_is_bounded() {
        // Nine levels of nine aliases each: 9^9 scalars once expanded.
        let mut text = String::from("l0: &l0 x\n");
        for level in 1..=9 {
            let aliases = vec![format!("*l{}", level - 1); 9].join(", ");
            text.push_str(&format!("l{level}: &l{level} [{aliases}]\n"));
        }
        let error = parse_yaml(&text).expect_err("an exponential expansion");
        assert!(
            error
                .to_string()
                .contains(&format!("more than {MAX_NODES} nodes")),
            "{error}"
        );
        assert_eq!(
            parse_yaml("a: &a [1, 2]\nb: [*a, *a]\n"),
            Ok(json!({"a": [1, 2], "b": [[1, 2], [1, 2]]}))
        );
    }

    #[test]
    fn helpers_follow_go() {
        assert!(go_int_base0("-9223372036854775808"));
        assert!(!go_int_base0("-9223372036854775809"));
        assert!(go_int_base0("18446744073709551615"));
        assert!(!go_int_base0("+9223372036854775808"));
        assert!(float_form("5.") && float_form(".5e3") && !float_form("1e") && !float_form("."));
        assert!(underscores_ok("1_0.5") && !underscores_ok("1_.5") && !underscores_ok("1_"));
    }
}
