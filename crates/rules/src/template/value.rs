//! The escaping table, and the conversion of data into template values with every string and
//! key escaped on entry.

use std::collections::BTreeMap;
use std::sync::Arc;

use minijinja::Value;
use minijinja::value::{Enumerator, Object, ObjectRepr};

/// The escaping table: each character and the numeric entity that replaces it.
pub(crate) const TABLE: [(char, &str); 8] = [
    ('&', "&#38;"),
    ('<', "&#60;"),
    ('>', "&#62;"),
    ('"', "&#34;"),
    ('\'', "&#39;"),
    ('`', "&#96;"),
    ('@', "&#64;"),
    ('|', "&#124;"),
];

/// Replaces each character of the escaping table in `text` by its entity, in one pass.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match TABLE.iter().find(|(from, _)| *from == c) {
            Some((_, entity)) => out.push_str(entity),
            None => out.push(c),
        }
    }
    out
}

/// Decodes exactly the entities of the escaping table in `text`, in one pass; any other text,
/// other entities included, is kept as it is.
///
/// ```
/// use mintswarm_rules::template::decode;
///
/// assert_eq!(decode("&#60;Round 2&#62; &#38;#60;"), "<Round 2> &#60;");
/// ```
pub fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match TABLE.iter().find(|(_, entity)| tail.starts_with(entity)) {
            Some((c, entity)) => {
                out.push(*c);
                rest = &tail[entity.len()..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Converts JSON data into a template value: every string and key escaped, numbers, booleans
/// and null kept, and maps rebuilt sorted by key.
pub(crate) fn convert(data: &serde_json::Value) -> Value {
    match data {
        serde_json::Value::Null => Value::from(()),
        serde_json::Value::Bool(b) => Value::from(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else {
                Value::from(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        serde_json::Value::String(s) => Value::from(escape(s)),
        serde_json::Value::Array(items) => {
            Value::from(items.iter().map(convert).collect::<Vec<_>>())
        }
        serde_json::Value::Object(map) => Value::from(
            map.iter()
                .map(|(k, v)| (escape(k), convert(v)))
                .collect::<BTreeMap<String, Value>>(),
        ),
    }
}

/// An input with a prose body: it reads as its converted fields, and its escaped body is
/// reachable only through the `prose` filter.
#[derive(Debug)]
pub(crate) struct Artefact {
    /// The converted fields.
    pub(crate) fields: Value,
    /// The escaped prose body.
    pub(crate) prose: String,
}

impl Artefact {
    /// Converts `data` and escapes `prose` into an artefact value.
    pub(crate) fn value(data: &serde_json::Value, prose: &str) -> Value {
        Value::from_object(Artefact {
            fields: convert(data),
            prose: escape(prose),
        })
    }
}

impl Object for Artefact {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        match self.fields.kind() {
            minijinja::value::ValueKind::Map => ObjectRepr::Map,
            minijinja::value::ValueKind::Seq => ObjectRepr::Seq,
            _ => ObjectRepr::Plain,
        }
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.fields.get_item(key).ok().filter(|v| !v.is_undefined())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        match self.fields.try_iter() {
            Ok(iter) if self.repr() != ObjectRepr::Plain => {
                Enumerator::Values(iter.collect::<Vec<_>>())
            }
            _ => Enumerator::NonEnumerable,
        }
    }

    fn enumerator_len(self: &Arc<Self>) -> Option<usize> {
        self.fields.len()
    }

    fn is_true(self: &Arc<Self>) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_undoes_escape() {
        for (c, entity) in TABLE {
            assert_eq!(escape(&c.to_string()), entity);
            assert_eq!(decode(entity), c.to_string());
        }
        for text in [
            "&#38;",
            "&#60;",
            "a&b<c>\"'`@|",
            "&#38;#38;",
            "&amp;",
            "&",
            "&#6",
        ] {
            assert_eq!(decode(&escape(text)), text, "{text}");
        }
    }

    #[test]
    fn decode_keeps_other_entities() {
        assert_eq!(decode("&amp;&#65;&#60"), "&amp;&#65;&#60");
    }
}
