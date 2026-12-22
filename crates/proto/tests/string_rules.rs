//! The string and null rules of a data message are properties of the message, honoured by the
//! schema generator and the frontmatter reader alike: the fixture message `RulesData` of
//! `mintswarm-domain`'s `tests/fixtures/string_rules.proto`, attached to the header through
//! `schema::frontmatter_schema`, gets the string and never-null rules on its data fields and
//! today's rules on the header fields; the schema and `test_fixtures::read_with_fixture_rules`
//! give the same answer on every sample for `RulesData` and for `RulesDataChanged`, which differs
//! only in `body`'s rule, and the `body` sample's answer flips on both sides; and the domain's
//! generated rule table matches the descriptor for every message reachable from an
//! `artefact_data` option.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::artefact::{FieldRules, NullRule, StringRule, message_rules};
use mintswarm_domain::test_fixtures::STRING_RULES_DESCRIPTORS;
use mintswarm_proto::schema::{self, LINE, SINGLE_LINE};
use mintswarm_proto::test_fixtures::read_with_fixture_rules;
use prost_reflect::{DescriptorPool, FieldDescriptor, Kind, MessageDescriptor, Value as Reflected};
use serde_json::{Value, json};
use subset::problems;

const RULES: &str = "mintswarm.domain.fixtures.RulesData";
const CHANGED: &str = "mintswarm.domain.fixtures.RulesDataChanged";
const HEADER: &str = "mintswarm.runner.v1.StageResult";

/// The pool the domain build compiled the fixture and its rule table from.
fn fixture_pool() -> DescriptorPool {
    DescriptorPool::decode(STRING_RULES_DESCRIPTORS).expect("the fixture descriptors decode")
}

/// The plan frontmatter schema with the fixture message `data` as its data keys.
fn fixture_schema(pool: &DescriptorPool, data: &str) -> Value {
    let header = pool.get_message_by_name(HEADER).expect("the header");
    let kind = pool
        .get_enum_by_name("mintswarm.runner.v1.ArtefactKind")
        .and_then(|kinds| kinds.get_value_by_name("ARTEFACT_KIND_PLAN"))
        .expect("the plan kind");
    let data = pool.get_message_by_name(data).expect("the fixture message");
    let text = schema::frontmatter_schema(&header, &kind, Some(&data)).expect("the schema");
    serde_json::from_str(&text).expect("the schema is JSON")
}

#[test]
fn the_data_fields_carry_the_rules_and_the_header_keeps_its_own() {
    let pool = fixture_pool();
    let schema = fixture_schema(&pool, RULES);
    let properties = &schema["properties"];
    assert_eq!(
        properties["title"],
        json!({ "type": "string", "pattern": SINGLE_LINE })
    );
    assert_eq!(
        properties["summary"],
        json!({ "type": "string", "pattern": LINE })
    );
    assert_eq!(
        properties["body"],
        json!({ "type": "string", "minLength": 1 })
    );
    assert_eq!(properties["tags"]["type"], "array");
    assert_eq!(properties["items"]["type"], "array");
    assert_eq!(
        properties["items"]["items"]["properties"]["text"],
        json!({ "type": "string", "minLength": 1 })
    );
    assert_eq!(
        properties["note"]["type"],
        json!(["string", "null"]),
        "a multiline note keeps no pattern and may be null"
    );
    assert!(properties["note"].get("pattern").is_none());
    assert_eq!(properties["lead"]["type"], "object");
    let required: BTreeSet<&str> = schema["required"]
        .as_array()
        .expect("a required list")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for key in ["title", "summary", "body", "lead"] {
        assert!(required.contains(key), "{key} is required");
    }
    for key in ["tags", "items", "note"] {
        assert!(!required.contains(key), "{key} is not required");
    }

    let plan: Value = schema::frontmatter_schemas()
        .expect("the schemas generate")
        .into_iter()
        .find(|file| file.kind == "plan")
        .map(|file| serde_json::from_str(&file.text).expect("the plan schema is JSON"))
        .expect("a plan schema");
    let header = pool.get_message_by_name(HEADER).expect("the header");
    let header_keys: Vec<String> = header
        .fields()
        .map(|field| field.name().to_owned())
        .filter(|name| !schema::SAVER_FIELDS.contains(&name.as_str()))
        .collect();
    assert!(!header_keys.is_empty());
    let plan_required: BTreeSet<&str> = plan["required"]
        .as_array()
        .expect("the plan's required list")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for key in &header_keys {
        assert_eq!(properties[key], plan["properties"][key], "{key}");
        assert_eq!(
            required.contains(key.as_str()),
            plan_required.contains(key.as_str()),
            "{key}"
        );
    }
}

/// A plan frontmatter with the fixture's data keys, every rule kept, after `change`.
fn sample(change: impl FnOnce(&mut Value)) -> Value {
    let mut value = json!({
        "status": "complete",
        "artefact": "plan",
        "reason": "",
        "title": "a title",
        "summary": "a summary",
        "body": "a body",
        "tags": ["a"],
        "items": [{ "text": "an item" }],
        "note": "",
        "lead": { "text": "a lead" },
    });
    change(&mut value);
    value
}

/// The samples both readers are asked about, by name.
fn samples() -> Vec<(&'static str, Value)> {
    let remove = |key: &'static str| {
        sample(move |value| {
            value.as_object_mut().map(|object| object.remove(key));
        })
    };
    vec![
        ("kept", sample(|_| {})),
        (
            "multi-line body",
            sample(|v| v["body"] = json!("two\nlines")),
        ),
        ("empty body", sample(|v| v["body"] = json!(""))),
        ("empty summary", sample(|v| v["summary"] = json!(""))),
        (
            "multi-line summary",
            sample(|v| v["summary"] = json!("a\nb")),
        ),
        (
            "carriage return in summary",
            sample(|v| v["summary"] = json!("a\rb")),
        ),
        ("multi-line title", sample(|v| v["title"] = json!("a\nb"))),
        ("empty title", sample(|v| v["title"] = json!(""))),
        ("multi-line note", sample(|v| v["note"] = json!("a\r\nb"))),
        ("null note", sample(|v| v["note"] = Value::Null)),
        ("null tags", sample(|v| v["tags"] = Value::Null)),
        ("null items", sample(|v| v["items"] = Value::Null)),
        ("null lead", sample(|v| v["lead"] = Value::Null)),
        ("absent tags", remove("tags")),
        ("absent items", remove("items")),
        ("absent note", remove("note")),
        ("absent lead", remove("lead")),
        ("absent title", remove("title")),
        (
            "empty item text",
            sample(|v| v["items"][0]["text"] = json!("")),
        ),
        (
            "multi-line item text",
            sample(|v| v["items"][0]["text"] = json!("a\nb")),
        ),
        (
            "line break in reason",
            sample(|v| v["reason"] = json!("a\nb")),
        ),
    ]
}

/// Whether the schema and the frontmatter reader accept `value`, read with the rules of `message`.
fn answers(schema: &Value, value: &Value, message: &str) -> (bool, bool) {
    let by_schema = problems(value, schema).is_empty();
    let by_reader = read_with_fixture_rules(ArtefactKind::Plan, value.clone(), message).is_ok();
    (by_schema, by_reader)
}

#[test]
fn the_schema_and_the_reader_agree_and_a_changed_rule_flips_both() {
    let pool = fixture_pool();
    for message in [RULES, CHANGED] {
        let schema = fixture_schema(&pool, message);
        for (name, value) in samples() {
            let (by_schema, by_reader) = answers(&schema, &value, message);
            assert_eq!(by_schema, by_reader, "{message}: {name}");
        }
    }
    let body = sample(|v| v["body"] = json!("two\nlines"));
    assert_eq!(
        answers(&fixture_schema(&pool, RULES), &body, RULES),
        (true, true)
    );
    assert_eq!(
        answers(&fixture_schema(&pool, CHANGED), &body, CHANGED),
        (false, false)
    );
}

/// The full name of the option `name` of the `mintswarm.runner.v1` package.
fn option(name: &str) -> String {
    format!("mintswarm.runner.v1.{name}")
}

/// The value of `field`'s option `name`, when it is set.
fn field_option(field: &FieldDescriptor, name: &str) -> Option<Reflected> {
    let extension = field.parent_pool().get_extension_by_name(&option(name))?;
    let options = field.options();
    options
        .has_extension(&extension)
        .then(|| options.get_extension(&extension).into_owned())
}

/// Whether `message` carries the option `name`.
fn has_message_option(message: &MessageDescriptor, name: &str) -> bool {
    message
        .parent_pool()
        .get_extension_by_name(&option(name))
        .is_some_and(|extension| message.options().has_extension(&extension))
}

/// The rules the descriptor gives `field`: its string rule and its null rule.
fn expected(field: &FieldDescriptor) -> (Option<StringRule>, NullRule) {
    let string = (field.kind() == Kind::String).then(|| {
        if field_option(field, "multiline") == Some(Reflected::Bool(true)) {
            return StringRule::Multiline;
        }
        match field_option(field, "string_rule") {
            Some(Reflected::EnumNumber(1)) => StringRule::Line,
            Some(Reflected::EnumNumber(2)) => StringRule::Text,
            _ => StringRule::SingleLine,
        }
    });
    let never_null = field.parent_message().options().has_extension(
        &field
            .parent_pool()
            .get_extension_by_name(&option("never_null"))
            .expect("the never_null option is defined"),
    );
    let null = if field_option(field, "present") == Some(Reflected::Bool(true)) {
        NullRule::Present
    } else if field.is_list() && never_null {
        NullRule::NeverNull
    } else {
        NullRule::Allowed
    };
    (string, null)
}

#[test]
fn the_domain_table_matches_the_descriptor_for_every_data_message() {
    let pool = mintswarm_proto::descriptor_pool().expect("the crate's pool decodes");
    let mut queue: Vec<MessageDescriptor> = ArtefactKind::ALL
        .iter()
        .filter_map(|kind| kind.data_message())
        .map(|name| pool.get_message_by_name(name).expect("the data message"))
        .collect();
    assert!(!queue.is_empty());
    let mut seen = BTreeSet::new();
    while let Some(message) = queue.pop() {
        if !seen.insert(message.full_name().to_owned()) {
            continue;
        }
        let rules = message_rules(message.full_name())
            .unwrap_or_else(|| panic!("{} has no rules", message.full_name()));
        let names: Vec<&str> = rules.fields.iter().map(|field| field.name).collect();
        let fields: Vec<FieldDescriptor> = message.fields().collect();
        assert_eq!(
            names,
            fields.iter().map(FieldDescriptor::name).collect::<Vec<_>>(),
            "{}",
            message.full_name()
        );
        for (field, rule) in fields.iter().zip(rules.fields) {
            let FieldRules {
                string,
                null,
                list,
                nested,
                ..
            } = *rule;
            assert_eq!((string, null), expected(field), "{}", field.full_name());
            assert_eq!(list, field.is_list(), "{}", field.full_name());
            match field.kind() {
                Kind::Message(inner) if !has_message_option(&inner, "external_schema") => {
                    assert_eq!(
                        nested.map(|nested| nested.name),
                        Some(inner.full_name()),
                        "{}",
                        field.full_name()
                    );
                    queue.push(inner);
                }
                _ => assert!(nested.is_none(), "{}", field.full_name()),
            }
        }
    }
}
