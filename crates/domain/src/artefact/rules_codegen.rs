//! The generator of the string and null rule tables of the data messages, the rules
//! [`MessageRules`](super::MessageRules) holds: Rust source from each message's fields and their
//! `string_rule`, `multiline` and `present` options, and the message's `never_null` option.
//!
//! `build.rs` reads the protos and includes this file by `#[path]`; the crate compiles it only
//! for its tests, which feed it made-up messages. It works on plain data, so it needs no
//! descriptor types, and it refuses what `crates/proto/src/schema.rs` refuses for the same
//! options, so the table and the schemas never disagree on a message that builds.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The `StringRule` number of `line`: not empty, and no line feed.
pub const RULE_LINE: i32 = 1;

/// The `StringRule` number of `text`: not empty, and may span lines.
pub const RULE_TEXT: i32 = 2;

/// What a field's values are, as far as the rules go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A `string`.
    String,
    /// A message: the full name of the message whose rules apply inside, or `None` for a message
    /// the table does not describe, such as a placeholder with an external schema.
    Message(Option<String>),
    /// Any other kind: a bool, an integer or an enum.
    Other,
}

/// One field with its options, as `build.rs` reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The field's name, its serde key.
    pub name: String,
    /// What its values are.
    pub kind: FieldKind,
    /// Whether it is repeated.
    pub list: bool,
    /// Its `string_rule` number, 0 when not set.
    pub rule: i32,
    /// Whether its `multiline` option is set and true.
    pub multiline: bool,
    /// Whether its `present` option is set and true.
    pub present: bool,
}

/// One message with its fields, as `build.rs` reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// The message's full name, for example `mintswarm.runner.v1.PlanData`.
    pub name: String,
    /// Whether its `never_null` option is set and true.
    pub never_null: bool,
    /// Its fields, in their proto order.
    pub fields: Vec<Field>,
}

/// Whether `name` is a full proto message name: identifiers joined by single dots.
fn is_full_name(name: &str) -> bool {
    name.split('.').all(is_identifier)
}

/// Whether `name` is a proto identifier.
fn is_identifier(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The Rust expression of `field`'s string rule, `None` for a field that is not a string.
fn string_rule(message: &str, field: &Field) -> Result<String, String> {
    let at = format!("{message}.{}", field.name);
    if field.kind != FieldKind::String {
        if field.multiline {
            return Err(format!("{at} is marked multiline but is not a string"));
        }
        if field.rule != 0 {
            return Err(format!("{at} has a string rule but is not a string"));
        }
        return Ok("None".to_owned());
    }
    if field.multiline && field.rule != 0 {
        return Err(format!("{at} has a string rule and is marked multiline"));
    }
    let rule = match (field.multiline, field.rule) {
        (true, _) => "Multiline",
        (false, 0) => "SingleLine",
        (false, RULE_LINE) => "Line",
        (false, RULE_TEXT) => "Text",
        (false, other) => return Err(format!("{at} has the unknown string rule {other}")),
    };
    Ok(format!("Some(crate::artefact::StringRule::{rule})"))
}

/// The Rust expression of `field`'s null rule in a message whose `never_null` is `never_null`.
fn null_rule(message: &str, field: &Field, never_null: bool) -> Result<&'static str, String> {
    if field.present {
        if !field.list && !matches!(field.kind, FieldKind::Message(_)) {
            return Err(format!(
                "{message}.{} is marked present but is neither repeated nor a message",
                field.name
            ));
        }
        return Ok("Present");
    }
    Ok(if field.list && never_null {
        "NeverNull"
    } else {
        "Allowed"
    })
}

/// The Rust source of a rule table: one `static` [`MessageRules`](super::MessageRules) per
/// message, named `<prefix>_<index>`, and `pub(crate) static <prefix>`, the slice of them all
/// sorted by full name, which a binary search reads.
///
/// A field's `multiline` makes its rule `Multiline`, its `string_rule` `Line` or `Text`, and a
/// string with neither is `SingleLine`; a field that is not a string has none. A `present` field
/// is `Present`, a repeated field of a `never_null` message `NeverNull`, and any other
/// `Allowed`. A nested message points to its own entry. It refuses, naming the culprit: a string
/// rule or `multiline` on a field that is not a string, a string rule beside `multiline`, an
/// unknown string rule, `present` on a scalar field, a message named twice, a nested message
/// with no entry, and a malformed message or field name.
pub fn generate(prefix: &str, messages: &[Message]) -> Result<String, String> {
    let mut sorted: BTreeMap<&str, &Message> = BTreeMap::new();
    for message in messages {
        if !is_full_name(&message.name) {
            return Err(format!("`{}` is not a full message name", message.name));
        }
        if sorted.insert(&message.name, message).is_some() {
            return Err(format!("{} is named twice", message.name));
        }
    }
    let index: BTreeMap<&str, usize> = sorted
        .keys()
        .enumerate()
        .map(|(number, name)| (*name, number))
        .collect();

    // Writing to a String cannot fail, so every `writeln!` result is ignored.
    let mut out = String::new();
    for (number, (name, message)) in sorted.iter().enumerate() {
        let _ = writeln!(
            out,
            "static {prefix}_{number}: crate::artefact::MessageRules = \
             crate::artefact::MessageRules {{\n    name: \"{name}\",\n    fields: &["
        );
        for field in &message.fields {
            if !is_identifier(&field.name) {
                return Err(format!("{name}: `{}` is not a field name", field.name));
            }
            let string = string_rule(name, field)?;
            let null = null_rule(name, field, message.never_null)?;
            let nested = match &field.kind {
                FieldKind::Message(Some(nested)) => {
                    let number = index.get(nested.as_str()).ok_or_else(|| {
                        format!("{name}.{}: the message {nested} has no entry", field.name)
                    })?;
                    format!("Some(&{prefix}_{number})")
                }
                FieldKind::Message(None) | FieldKind::String | FieldKind::Other => {
                    "None".to_owned()
                }
            };
            let _ = writeln!(
                out,
                "        crate::artefact::FieldRules {{\n            name: \"{}\",\n            \
                 string: {string},\n            null: crate::artefact::NullRule::{null},\n            \
                 list: {},\n            nested: {nested},\n        }},",
                field.name, field.list
            );
        }
        out.push_str("    ],\n};\n\n");
    }
    let _ = writeln!(
        out,
        "/// The rules of every message the table holds, sorted by full name.\n\
         pub(crate) static {prefix}: [&crate::artefact::MessageRules; {}] = [",
        sorted.len()
    );
    for number in 0..sorted.len() {
        let _ = writeln!(out, "    &{prefix}_{number},");
    }
    out.push_str("];\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{Field, FieldKind, Message, RULE_LINE, RULE_TEXT, generate};

    fn field(name: &str, kind: FieldKind) -> Field {
        Field {
            name: name.to_owned(),
            kind,
            list: false,
            rule: 0,
            multiline: false,
            present: false,
        }
    }

    fn message(name: &str, never_null: bool, fields: Vec<Field>) -> Message {
        Message {
            name: name.to_owned(),
            never_null,
            fields,
        }
    }

    fn good() -> Vec<Message> {
        let mut line = field("line", FieldKind::String);
        line.rule = RULE_LINE;
        let mut text = field("text", FieldKind::String);
        text.rule = RULE_TEXT;
        let mut note = field("note", FieldKind::String);
        note.multiline = true;
        let mut tags = field("tags", FieldKind::String);
        tags.list = true;
        let mut lead = field("lead", FieldKind::Message(Some("a.Inner".to_owned())));
        lead.present = true;
        vec![
            message(
                "a.Outer",
                true,
                vec![
                    field("title", FieldKind::String),
                    line,
                    text,
                    note,
                    tags,
                    lead,
                    field("count", FieldKind::Other),
                    field("placeholder", FieldKind::Message(None)),
                ],
            ),
            message("a.Inner", false, vec![field("a", FieldKind::String)]),
        ]
    }

    #[test]
    fn a_good_table_generates_sorted_with_each_rule() {
        let source = generate("RULES", &good()).expect("the table generates");
        let inner = source.find("name: \"a.Inner\"").expect("inner is there");
        let outer = source.find("name: \"a.Outer\"").expect("outer is there");
        assert!(inner < outer, "sorted by name");
        for expected in [
            "StringRule::SingleLine",
            "StringRule::Line",
            "StringRule::Text",
            "StringRule::Multiline",
            "NullRule::NeverNull",
            "NullRule::Present",
            "NullRule::Allowed",
            "nested: Some(&RULES_0)",
            "pub(crate) static RULES: [&crate::artefact::MessageRules; 2]",
        ] {
            assert!(source.contains(expected), "{expected} in\n{source}");
        }
    }

    #[test]
    fn an_empty_table_generates() {
        let source = generate("RULES", &[]).expect("the table generates");
        assert!(source.contains("[&crate::artefact::MessageRules; 0]"));
    }

    /// The good table with `change` applied to its outer message.
    fn changed(change: impl FnOnce(&mut Message)) -> Result<String, String> {
        let mut messages = good();
        change(&mut messages[0]);
        generate("RULES", &messages)
    }

    #[test]
    fn each_bad_option_is_refused_naming_the_field() {
        let refused = [
            changed(|m| m.fields[6].rule = RULE_LINE),
            changed(|m| m.fields[6].multiline = true),
            changed(|m| m.fields[3].rule = RULE_TEXT),
            changed(|m| m.fields[0].rule = 7),
            changed(|m| m.fields[0].present = true),
            changed(|m| m.fields[0].name = "bad name".to_owned()),
        ];
        for result in refused {
            let error = result.expect_err("the option is refused");
            assert!(error.starts_with("a.Outer"), "{error}");
        }
    }

    #[test]
    fn a_bad_message_list_is_refused() {
        let mut twice = good();
        twice.push(twice[1].clone());
        assert!(generate("RULES", &twice).is_err());
        let mut dangling = good();
        dangling.pop();
        assert!(generate("RULES", &dangling).is_err());
        let mut malformed = good();
        malformed[1].name = "a..Inner".to_owned();
        assert!(generate("RULES", &malformed).is_err());
    }
}
