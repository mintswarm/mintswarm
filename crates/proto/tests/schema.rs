//! The generated `StageResult` schema: it uses only the keyword subset, a
//! fully populated message and the stage-result fixtures fit it exactly, and
//! the walker maps an `int32` to its whole range, refuses the field kinds the
//! subset cannot describe, and a
//! repeated field of a message with an external schema is a `$ref`. The data
//! shapes' generator honours the `multiline`, `present` and `positive` options
//! and 64-bit integers in serde naming, refuses each option on the wrong field
//! kind, refuses a `string_rule` beside `multiline` and an unknown
//! `string_rule`, and refuses an empty or repeated `data_kind`. The
//! frontmatter generator writes a data-only kind's schema as its data message
//! alone, and refuses the data-only option without `artefact_data` or beside
//! `artefact_without_frontmatter`.

#![cfg(test)]

mod common;
mod subset;

use std::collections::BTreeSet;
use std::path::Path;

use common::full_stage_result;
use mintswarm_proto::prost_types::field_descriptor_proto::{Label, Type};
use mintswarm_proto::prost_types::{
    DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto,
    FileDescriptorProto, MessageOptions, OneofDescriptorProto,
};
use mintswarm_proto::runner::v1::{
    QuestionKind, QuestionReferenceKind, QuestionShape, StageStatus,
};
use mintswarm_proto::schema::{self, Error, ExternalSchemaProblem};
use prost_reflect::DescriptorPool;
use serde_json::Value;
use subset::problems;

/// The keywords the generated schema may use.
const KEYWORDS: [&str; 7] = [
    "type",
    "enum",
    "properties",
    "additionalProperties",
    "items",
    "minimum",
    "maximum",
];

/// The generated schema's text.
fn generated() -> String {
    schema::stage_result_schema().expect("the schema generates")
}

/// The generated schema, parsed.
fn generated_value() -> Value {
    serde_json::from_str(&generated()).expect("the schema is JSON")
}

/// The stage-result fixtures, by file name.
fn fixtures() -> Vec<(String, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stage-results");
    let mut fixtures: Vec<(String, Value)> = std::fs::read_dir(&dir)
        .expect("fixtures directory")
        .map(|entry| {
            let path = entry.expect("directory entry").path();
            let text = std::fs::read_to_string(&path).expect("fixture reads");
            let name = path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned();
            (name, serde_json::from_str(&text).expect("fixture is JSON"))
        })
        .collect();
    fixtures.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(fixtures.len() >= 3, "read {} fixtures", fixtures.len());
    fixtures
}

#[test]
fn generation_is_reproducible() {
    assert_eq!(generated(), generated());
}

/// Checks that `schema` uses only [`KEYWORDS`], never allows additional
/// properties and lists no zero enum value.
fn check_subset(schema: &Value, at: &str) {
    let object = schema
        .as_object()
        .unwrap_or_else(|| panic!("{at} is an object"));
    for (key, value) in object {
        assert!(KEYWORDS.contains(&key.as_str()), "{at} uses {key}");
        match key.as_str() {
            "additionalProperties" => assert_eq!(value, &Value::Bool(false), "{at}"),
            "enum" => {
                let names = value.as_array().unwrap_or_else(|| panic!("{at}.enum"));
                assert!(!names.is_empty(), "{at}.enum is empty");
                for name in names {
                    let name = name.as_str().unwrap_or_else(|| panic!("{at}.enum"));
                    assert!(!name.ends_with("UNSPECIFIED"), "{at} lists {name}");
                }
            }
            "properties" => {
                let properties = value.as_object().unwrap_or_else(|| panic!("{at}"));
                for (name, property) in properties {
                    check_subset(property, &format!("{at}.{name}"));
                }
            }
            "items" => check_subset(value, &format!("{at}[]")),
            _ => {}
        }
    }
}

#[test]
fn uses_only_the_keyword_subset() {
    check_subset(&generated_value(), "$");
}

/// Checks that `value`'s keys at every object are exactly the schema's
/// properties, and that each enum value is in its list.
fn check_exact(value: &Value, schema: &Value, at: &str) {
    if let Some(names) = schema.get("enum").and_then(Value::as_array) {
        assert!(names.contains(value), "{at}: {value} is not in {names:?}");
    }
    match schema["type"].as_str() {
        Some("object") => {
            let object = value
                .as_object()
                .unwrap_or_else(|| panic!("{at} is an object"));
            let properties = schema["properties"].as_object().expect("properties");
            let keys: BTreeSet<&String> = object.keys().collect();
            let allowed: BTreeSet<&String> = properties.keys().collect();
            assert_eq!(keys, allowed, "{at}");
            for (key, field) in object {
                check_exact(field, &properties[key], &format!("{at}.{key}"));
            }
        }
        Some("array") => {
            let items = value
                .as_array()
                .unwrap_or_else(|| panic!("{at} is an array"));
            assert!(!items.is_empty(), "{at} is empty");
            for (index, item) in items.iter().enumerate() {
                check_exact(item, &schema["items"], &format!("{at}[{index}]"));
            }
        }
        _ => {}
    }
}

/// The names of the generated Rust enum's non-zero values.
fn rust_names<E: TryFrom<i32>>(name: fn(&E) -> &'static str) -> Vec<Value> {
    (1..)
        .map_while(|number| E::try_from(number).ok())
        .map(|value| Value::from(name(&value)))
        .collect()
}

#[test]
fn full_stage_result_matches_the_schema() {
    let schema = generated_value();
    let json =
        mintswarm_proto::json::serialize(&full_stage_result(), serde_json::value::Serializer)
            .expect("serialises");
    check_exact(&json, &schema, "$");

    let question = &schema["properties"]["questions"]["items"]["properties"];
    let reference = &question["references"]["items"]["properties"];
    let lists = [
        (
            "StageStatus",
            &schema["properties"]["status"]["enum"],
            rust_names(StageStatus::as_str_name),
        ),
        (
            "QuestionKind",
            &question["kind"]["enum"],
            rust_names(QuestionKind::as_str_name),
        ),
        (
            "QuestionShape",
            &question["shape"]["enum"],
            rust_names(QuestionShape::as_str_name),
        ),
        (
            "QuestionReferenceKind",
            &reference["kind"]["enum"],
            rust_names(QuestionReferenceKind::as_str_name),
        ),
    ];
    for (name, list, expected) in lists {
        assert_eq!(list.as_array(), Some(&expected), "{name}");
    }
}

#[test]
fn stage_result_fixtures_validate() {
    let schema = generated_value();
    for (name, fixture) in fixtures() {
        assert_eq!(problems(&fixture, &schema), Vec::<String>::new(), "{name}");
    }
}

#[test]
fn an_unknown_key_fails_validation() {
    let schema = generated_value();
    for (name, fixture) in fixtures() {
        let mut copy = fixture;
        copy["unknownKey"] = Value::Bool(true);
        assert!(!problems(&copy, &schema).is_empty(), "{name}");
    }

    let (_, mut nested) = fixtures()
        .into_iter()
        .find(|(name, _)| name == "needs-input.json")
        .expect("needs-input.json");
    nested["questions"][0]["unknownKey"] = Value::Bool(true);
    assert!(!problems(&nested, &schema).is_empty());
}

/// A change that breaks a fixture.
type Mutation = fn(&mut Value);

#[test]
fn a_wrong_type_or_enum_name_fails_validation() {
    let schema = generated_value();
    let (_, fixture) = fixtures()
        .into_iter()
        .find(|(name, _)| name == "needs-input.json")
        .expect("needs-input.json");
    let mutations: [(&str, Mutation); 8] = [
        ("a string for an array", |value| {
            value["outputs"] = Value::from("x");
        }),
        ("an unknown enum name", |value| {
            value["status"] = Value::from("STAGE_STATUS_DONE");
        }),
        ("an object for a string", |value| {
            value["outputs"][0]["path"] = serde_json::json!({});
        }),
        ("a number for an object in an array", |value| {
            value["outputs"][0] = Value::from(1);
        }),
        ("an unknown nested enum name", |value| {
            value["questions"][0]["kind"] = Value::from("QUESTION_KIND_MAYBE");
        }),
        ("a negative round", |value| {
            value["round"] = Value::from(-1);
        }),
        ("a round above u32", |value| {
            value["round"] = Value::from(u64::from(u32::MAX) + 1);
        }),
        ("a string for an integer", |value| {
            value["round"] = Value::from("1");
        }),
    ];
    for (name, mutate) in mutations {
        let mut copy = fixture.clone();
        mutate(&mut copy);
        assert!(!problems(&copy, &schema).is_empty(), "{name}");
    }
}

/// A field of `kind`, optionally of the named message type and in a oneof.
fn field(
    name: &str,
    kind: Type,
    type_name: Option<&str>,
    oneof: Option<i32>,
) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.to_owned()),
        number: Some(1),
        label: Some(Label::Optional.into()),
        r#type: Some(kind.into()),
        type_name: type_name.map(str::to_owned),
        oneof_index: oneof,
        ..FieldDescriptorProto::default()
    }
}

/// A message named `name` with `fields` and `oneofs`.
fn message(name: &str, fields: Vec<FieldDescriptorProto>, oneofs: &[&str]) -> DescriptorProto {
    DescriptorProto {
        name: Some(name.to_owned()),
        field: fields,
        oneof_decl: oneofs
            .iter()
            .map(|oneof| OneofDescriptorProto {
                name: Some((*oneof).to_owned()),
                ..OneofDescriptorProto::default()
            })
            .collect(),
        ..DescriptorProto::default()
    }
}

/// A message with one map field `a` from string to string.
fn map_message() -> DescriptorProto {
    let mut a = field("a", Type::Message, Some(".test.v1.WithMap.AEntry"), None);
    a.label = Some(Label::Repeated.into());
    let mut value = field("value", Type::String, None, None);
    value.number = Some(2);
    let mut entry = message(
        "AEntry",
        vec![field("key", Type::String, None, None), value],
        &[],
    );
    entry.options = Some(MessageOptions {
        map_entry: Some(true),
        ..MessageOptions::default()
    });
    let mut with_map = message("WithMap", vec![a], &[]);
    with_map.nested_type = vec![entry];
    with_map
}

/// An enum with a zero and a negative value.
fn negative_enum() -> EnumDescriptorProto {
    let value = |name: &str, number| EnumValueDescriptorProto {
        name: Some(name.to_owned()),
        number: Some(number),
        ..EnumValueDescriptorProto::default()
    };
    EnumDescriptorProto {
        name: Some("Signed".to_owned()),
        value: vec![value("SIGNED_UNSPECIFIED", 0), value("SIGNED_NEGATIVE", -1)],
        ..EnumDescriptorProto::default()
    }
}

/// A minimal stand-in for `google/protobuf/timestamp.proto`.
fn timestamp_file() -> FileDescriptorProto {
    let mut nanos = field("nanos", Type::Int32, None, None);
    nanos.number = Some(2);
    FileDescriptorProto {
        name: Some("google/protobuf/timestamp.proto".to_owned()),
        package: Some("google.protobuf".to_owned()),
        syntax: Some("proto3".to_owned()),
        message_type: vec![message(
            "Timestamp",
            vec![field("seconds", Type::Int64, None, None), nanos],
            &[],
        )],
        ..FileDescriptorProto::default()
    }
}

/// The generator's result for the message `name` of a hand-made pool.
fn generate(name: &str) -> Result<Value, Error> {
    let mut second = field("b", Type::Bool, None, Some(0));
    second.number = Some(2);
    let mut optional = field("a", Type::String, None, Some(0));
    optional.proto3_optional = Some(true);
    let file = FileDescriptorProto {
        name: Some("test/v1/kinds.proto".to_owned()),
        package: Some("test.v1".to_owned()),
        syntax: Some("proto3".to_owned()),
        dependency: vec!["google/protobuf/timestamp.proto".to_owned()],
        enum_type: vec![negative_enum()],
        message_type: vec![
            message("WithInt32", vec![field("a", Type::Int32, None, None)], &[]),
            message(
                "WithUint32",
                vec![field("a", Type::Uint32, None, None)],
                &[],
            ),
            message("WithInt64", vec![field("a", Type::Int64, None, None)], &[]),
            message(
                "WithUint64",
                vec![field("a", Type::Uint64, None, None)],
                &[],
            ),
            message("WithFloat", vec![field("a", Type::Float, None, None)], &[]),
            message(
                "WithDouble",
                vec![field("a", Type::Double, None, None)],
                &[],
            ),
            message("WithBytes", vec![field("a", Type::Bytes, None, None)], &[]),
            message(
                "WithOneof",
                vec![field("a", Type::String, None, Some(0)), second],
                &["choice"],
            ),
            message(
                "Recursive",
                vec![field(
                    "next",
                    Type::Message,
                    Some(".test.v1.Recursive"),
                    None,
                )],
                &[],
            ),
            message("WithOptional", vec![optional], &["_a"]),
            map_message(),
            message(
                "WithTimestamp",
                vec![field(
                    "a",
                    Type::Message,
                    Some(".google.protobuf.Timestamp"),
                    None,
                )],
                &[],
            ),
            message(
                "WithNegativeEnum",
                vec![field("a", Type::Enum, Some(".test.v1.Signed"), None)],
                &[],
            ),
        ],
        ..FileDescriptorProto::default()
    };
    let mut pool = DescriptorPool::new();
    pool.add_file_descriptor_proto(timestamp_file())
        .expect("the timestamp file builds");
    pool.add_file_descriptor_proto(file)
        .expect("the test file builds");
    let descriptor = pool
        .get_message_by_name(&format!("test.v1.{name}"))
        .expect("the message exists");
    schema::message_schema(&descriptor)
}

#[test]
fn unsupported_kinds_are_refused() {
    let refused = [
        ("WithInt64", "int64"),
        ("WithUint64", "uint64"),
        ("WithFloat", "float"),
        ("WithDouble", "double"),
        ("WithBytes", "bytes"),
        ("WithOneof", "oneof"),
        ("WithMap", "map"),
        ("WithTimestamp", "well-known type"),
        ("WithNegativeEnum", "negative enum value"),
    ];
    for (name, expected) in refused {
        match generate(name) {
            Err(Error::UnsupportedKind { kind, .. }) => assert_eq!(kind, expected, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    assert!(matches!(
        generate("Recursive"),
        Err(Error::Recursion { .. })
    ));
    let unsigned = generate("WithUint32").expect("a uint32 field maps");
    assert_eq!(
        unsigned["properties"]["a"],
        serde_json::json!({ "type": "integer", "minimum": 0, "maximum": u32::MAX })
    );
    let signed = generate("WithInt32").expect("an int32 field maps");
    assert_eq!(
        signed["properties"]["a"],
        serde_json::json!({ "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX })
    );
    let optional = generate("WithOptional").expect("a proto3 optional field maps");
    assert_eq!(optional["properties"]["a"]["type"], "string");
}

/// The number of the `mintswarm.runner.v1.positive` field option.
const POSITIVE_OPTION: u32 = 50110;

/// `field` encoded with its options holding `positive = true`, appended by
/// hand because `prost_types` options drop extensions.
fn positive_field(field: &FieldDescriptorProto) -> Vec<u8> {
    use prost::encoding::{WireType, encode_key, encode_varint};
    let mut options = Vec::new();
    encode_key(POSITIVE_OPTION, WireType::Varint, &mut options);
    encode_varint(1, &mut options);
    let mut bytes = prost::Message::encode_to_vec(field);
    encode_key(8, WireType::LengthDelimited, &mut bytes);
    encode_varint(options.len() as u64, &mut bytes);
    bytes.extend(options);
    bytes
}

/// `value` appended to `bytes` as the length-delimited field `tag`.
fn append_message(bytes: &mut Vec<u8>, tag: u32, value: &[u8]) {
    use prost::encoding::{WireType, encode_key, encode_varint};
    encode_key(tag, WireType::LengthDelimited, bytes);
    encode_varint(value.len() as u64, bytes);
    bytes.extend_from_slice(value);
}

/// The generator's result for the message `name` of a test file added to the
/// crate's own pool, where each message has one field `a` marked positive:
/// `Single` a `uint32`, `Repeated` a repeated `uint32` and `Text` a `string`.
fn generate_positive(name: &str) -> Result<Value, Error> {
    let mut repeated = field("a", Type::Uint32, None, None);
    repeated.label = Some(Label::Repeated.into());
    let messages = [
        ("Single", field("a", Type::Uint32, None, None)),
        ("Repeated", repeated),
        ("Text", field("a", Type::String, None, None)),
    ];
    let file = FileDescriptorProto {
        name: Some("test/v1/positive.proto".to_owned()),
        package: Some("test.v1".to_owned()),
        syntax: Some("proto3".to_owned()),
        dependency: vec!["mintswarm/runner/v1/artefact.proto".to_owned()],
        ..FileDescriptorProto::default()
    };
    let mut bytes = prost::Message::encode_to_vec(&file);
    for (message_name, message_field) in &messages {
        let mut message_bytes = prost::Message::encode_to_vec(&message(message_name, vec![], &[]));
        append_message(&mut message_bytes, 2, &positive_field(message_field));
        append_message(&mut bytes, 4, &message_bytes);
    }
    let mut pool = mintswarm_proto::descriptor_pool()
        .expect("the crate's pool decodes")
        .clone();
    pool.decode_file_descriptor_proto(bytes.as_slice())
        .expect("the test file builds");
    let descriptor = pool
        .get_message_by_name(&format!("test.v1.{name}"))
        .expect("the message exists");
    schema::message_schema(&descriptor)
}

#[test]
fn a_positive_field_has_minimum_one() {
    let single = generate_positive("Single").expect("a positive uint32 field maps");
    assert_eq!(
        single["properties"]["a"],
        serde_json::json!({ "type": "integer", "minimum": 1, "maximum": u32::MAX })
    );
    let repeated = generate_positive("Repeated").expect("a positive repeated uint32 field maps");
    assert_eq!(repeated["properties"]["a"]["type"], "array");
    assert_eq!(
        repeated["properties"]["a"]["items"],
        serde_json::json!({ "type": "integer", "minimum": 1, "maximum": u32::MAX })
    );
}

#[test]
fn a_positive_field_of_another_kind_is_refused() {
    assert!(matches!(
        generate_positive("Text"),
        Err(Error::PositiveKind { .. })
    ));
}

/// The number of the `mintswarm.runner.v1.external_schema` message option.
const EXTERNAL_SCHEMA_OPTION: u32 = 50120;

/// `message` encoded with its options holding `external_schema = reference`,
/// appended by hand because `prost_types` options drop extensions.
fn external_message(message: &DescriptorProto, reference: &str) -> Vec<u8> {
    use prost::encoding::{WireType, encode_key, encode_varint};
    let mut options = Vec::new();
    encode_key(
        EXTERNAL_SCHEMA_OPTION,
        WireType::LengthDelimited,
        &mut options,
    );
    encode_varint(reference.len() as u64, &mut options);
    options.extend_from_slice(reference.as_bytes());
    let mut bytes = prost::Message::encode_to_vec(message);
    append_message(&mut bytes, 7, &options);
    bytes
}

/// The generator's result for the message `name` of a test file added to the
/// crate's own pool. `Ref` is an empty message with an external schema,
/// `RefWithFields` one with a field and `RefEmpty` one whose option is empty;
/// `Repeated` holds a repeated `Ref`, `Singular` a singular one, `WithFields`
/// a repeated `RefWithFields` and `Empty` a repeated `RefEmpty`.
fn generate_external(name: &str) -> Result<Value, Error> {
    let uses = |type_name: &str, repeated: bool| {
        let mut a = field("a", Type::Message, Some(type_name), None);
        if repeated {
            a.label = Some(Label::Repeated.into());
        }
        a
    };
    let file = FileDescriptorProto {
        name: Some("test/v1/external.proto".to_owned()),
        package: Some("test.v1".to_owned()),
        syntax: Some("proto3".to_owned()),
        dependency: vec!["mintswarm/runner/v1/artefact.proto".to_owned()],
        message_type: vec![
            message("Repeated", vec![uses(".test.v1.Ref", true)], &[]),
            message("Singular", vec![uses(".test.v1.Ref", false)], &[]),
            message(
                "WithFields",
                vec![uses(".test.v1.RefWithFields", true)],
                &[],
            ),
            message("Empty", vec![uses(".test.v1.RefEmpty", true)], &[]),
        ],
        ..FileDescriptorProto::default()
    };
    let mut bytes = prost::Message::encode_to_vec(&file);
    let referenced = [
        (message("Ref", vec![], &[]), "other.schema.yaml#/$defs/A"),
        (
            message(
                "RefWithFields",
                vec![field("b", Type::String, None, None)],
                &[],
            ),
            "other.schema.yaml#/$defs/A",
        ),
        (message("RefEmpty", vec![], &[]), ""),
    ];
    for (descriptor, reference) in &referenced {
        append_message(&mut bytes, 4, &external_message(descriptor, reference));
    }
    let mut pool = mintswarm_proto::descriptor_pool()
        .expect("the crate's pool decodes")
        .clone();
    pool.decode_file_descriptor_proto(bytes.as_slice())
        .expect("the test file builds");
    let descriptor = pool
        .get_message_by_name(&format!("test.v1.{name}"))
        .expect("the message exists");
    schema::message_schema(&descriptor)
}

#[test]
fn a_repeated_field_of_an_external_message_is_a_reference() {
    let repeated = generate_external("Repeated").expect("a repeated reference maps");
    assert_eq!(
        repeated["properties"]["a"],
        serde_json::json!({
            "type": "array",
            "items": { "$ref": "other.schema.yaml#/$defs/A" },
        })
    );
}

#[test]
fn an_external_message_used_otherwise_is_refused() {
    let refused = [
        (
            "Singular",
            "test.v1.Singular.a",
            ExternalSchemaProblem::Singular,
        ),
        (
            "WithFields",
            "test.v1.RefWithFields",
            ExternalSchemaProblem::HasFields,
        ),
        ("Empty", "test.v1.RefEmpty", ExternalSchemaProblem::Empty),
    ];
    for (name, expected_at, expected) in refused {
        match generate_external(name) {
            Err(Error::ExternalSchema { at, problem }) => {
                assert_eq!((at.as_str(), problem), (expected_at, expected), "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
}

/// The numbers of the `mintswarm.runner.v1.multiline` and `present` field
/// options and of the `data_kind` message option.
const MULTILINE_OPTION: u32 = 50111;
const PRESENT_OPTION: u32 = 50112;
/// The number of the `string_rule` field option; [`flagged_field`] writes it
/// as 1, `STRING_RULE_LINE`.
const STRING_RULE_OPTION: u32 = 50113;
const DATA_KIND_OPTION: u32 = 50121;

/// `field` encoded with the bool options `flags` set to true, appended by
/// hand because `prost_types` options drop extensions.
fn flagged_field(field: &FieldDescriptorProto, flags: &[u32]) -> Vec<u8> {
    use prost::encoding::{WireType, encode_key, encode_varint};
    let mut options = Vec::new();
    for flag in flags {
        encode_key(*flag, WireType::Varint, &mut options);
        encode_varint(1, &mut options);
    }
    let mut bytes = prost::Message::encode_to_vec(field);
    if !options.is_empty() {
        append_message(&mut bytes, 8, &options);
    }
    bytes
}

/// A message named `name` whose fields are `fields`, each already encoded,
/// with the `data_kind` option set to `kind` when it is given.
fn data_message(name: &str, fields: &[Vec<u8>], kind: Option<&str>) -> Vec<u8> {
    use prost::encoding::{WireType, encode_key, encode_varint};
    let mut bytes = prost::Message::encode_to_vec(&message(name, vec![], &[]));
    for field in fields {
        append_message(&mut bytes, 2, field);
    }
    if let Some(kind) = kind {
        let mut options = Vec::new();
        encode_key(DATA_KIND_OPTION, WireType::LengthDelimited, &mut options);
        encode_varint(kind.len() as u64, &mut options);
        options.extend_from_slice(kind.as_bytes());
        append_message(&mut bytes, 7, &options);
    }
    bytes
}

/// The crate's own pool with a test file holding `messages`, each already
/// encoded, added to it.
fn data_pool(messages: &[Vec<u8>]) -> DescriptorPool {
    let file = FileDescriptorProto {
        name: Some("test/v1/data.proto".to_owned()),
        package: Some("test.v1".to_owned()),
        syntax: Some("proto3".to_owned()),
        dependency: vec!["mintswarm/runner/v1/artefact.proto".to_owned()],
        ..FileDescriptorProto::default()
    };
    let mut bytes = prost::Message::encode_to_vec(&file);
    for encoded in messages {
        append_message(&mut bytes, 4, encoded);
    }
    let mut pool = mintswarm_proto::descriptor_pool()
        .expect("the crate's pool decodes")
        .clone();
    pool.decode_file_descriptor_proto(bytes.as_slice())
        .expect("the test file builds");
    pool
}

/// A singular field `name` numbered `number` of `kind`.
fn numbered(name: &str, number: i32, kind: Type, type_name: Option<&str>) -> FieldDescriptorProto {
    let mut built = field(name, kind, type_name, None);
    built.number = Some(number);
    built
}

/// The data schema of kind `kind` among those `pool` generates.
fn data_schema(pool: &DescriptorPool, kind: &str) -> Value {
    let files = schema::data_schemas_in(pool).expect("the data schemas generate");
    let file = files
        .iter()
        .find(|file| file.kind == kind)
        .unwrap_or_else(|| panic!("no {kind} schema"));
    assert_eq!(file.file_name, format!("{kind}.schema.json"));
    serde_json::from_str(&file.text).expect("the schema is JSON")
}

#[test]
fn the_data_options_shape_the_serde_schema() {
    let mut list = numbered("list", 3, Type::String, None);
    list.label = Some(Label::Repeated.into());
    let mut absent_list = numbered("absent_list", 8, Type::String, None);
    absent_list.label = Some(Label::Repeated.into());
    let fields = [
        flagged_field(
            &numbered("text", 1, Type::String, None),
            &[MULTILINE_OPTION],
        ),
        flagged_field(&numbered("line", 2, Type::String, None), &[]),
        flagged_field(&list, &[PRESENT_OPTION]),
        flagged_field(
            &numbered("inner", 4, Type::Message, Some(".test.v1.Inner")),
            &[PRESENT_OPTION],
        ),
        flagged_field(
            &numbered("loose", 5, Type::Message, Some(".test.v1.Inner")),
            &[],
        ),
        flagged_field(&numbered("big", 6, Type::Uint64, None), &[]),
        flagged_field(&numbered("id", 7, Type::Fixed64, None), &[POSITIVE_OPTION]),
        flagged_field(&absent_list, &[]),
    ];
    let inner = [flagged_field(&numbered("a", 1, Type::String, None), &[])];
    let pool = data_pool(&[
        data_message("Shape", &fields, Some("shape")),
        data_message("Inner", &inner, None),
    ]);
    let shape = data_schema(&pool, "shape");
    let properties = &shape["properties"];
    assert_eq!(properties["text"], serde_json::json!({ "type": "string" }));
    assert_eq!(
        properties["line"],
        serde_json::json!({ "type": "string", "pattern": schema::SINGLE_LINE })
    );
    assert_eq!(properties["list"]["type"], "array");
    assert_eq!(properties["inner"]["type"], "object");
    assert_eq!(
        properties["loose"]["type"],
        serde_json::json!(["object", "null"])
    );
    assert_eq!(
        properties["absent_list"]["type"],
        serde_json::json!(["array", "null"])
    );
    assert_eq!(
        properties["big"],
        serde_json::json!({ "type": "integer", "minimum": 0, "maximum": u64::MAX })
    );
    assert_eq!(
        properties["id"],
        serde_json::json!({ "type": "integer", "minimum": 1, "maximum": u64::MAX })
    );
    assert_eq!(
        shape["required"],
        serde_json::json!(["big", "id", "inner", "line", "list", "text"])
    );
    assert_eq!(shape["additionalProperties"], false);
    assert_eq!(properties["inner"]["additionalProperties"], false);
}

#[test]
fn the_data_schemas_are_sorted_by_kind() {
    let text = [flagged_field(&numbered("a", 1, Type::String, None), &[])];
    let pool = data_pool(&[
        data_message("Zebra", &text, Some("zz_last")),
        data_message("Aardvark", &text, Some("aa_first")),
    ]);
    let kinds: Vec<String> = schema::data_schemas_in(&pool)
        .expect("the data schemas generate")
        .into_iter()
        .map(|file| file.kind)
        .collect();
    let mut sorted = kinds.clone();
    sorted.sort();
    assert_eq!(kinds, sorted);
    assert_eq!(kinds.first().map(String::as_str), Some("aa_first"));
    assert_eq!(kinds.last().map(String::as_str), Some("zz_last"));
}

#[test]
fn an_empty_or_repeated_data_kind_is_refused() {
    let text = [flagged_field(&numbered("a", 1, Type::String, None), &[])];
    let empty = data_pool(&[data_message("Empty", &text, Some(""))]);
    match schema::data_schemas_in(&empty) {
        Err(Error::DataKind { message, kind }) => {
            assert_eq!((message.as_str(), kind.as_str()), ("test.v1.Empty", ""));
        }
        other => panic!("an empty data kind: {other:?}"),
    }
    let twice = data_pool(&[
        data_message("First", &text, Some("twice")),
        data_message("Second", &text, Some("twice")),
    ]);
    match schema::data_schemas_in(&twice) {
        Err(Error::DataKind { kind, .. }) => assert_eq!(kind, "twice"),
        other => panic!("a repeated data kind: {other:?}"),
    }
}

#[test]
fn a_multiline_or_present_option_on_the_wrong_kind_is_refused() {
    let multiline = [flagged_field(
        &numbered("a", 1, Type::Uint32, None),
        &[MULTILINE_OPTION],
    )];
    let pool = data_pool(&[data_message("Multi", &multiline, Some("multi"))]);
    assert!(matches!(
        schema::data_schemas_in(&pool),
        Err(Error::MultilineKind { field }) if field == "test.v1.Multi.a"
    ));
    let present = [flagged_field(
        &numbered("a", 1, Type::String, None),
        &[PRESENT_OPTION],
    )];
    let pool = data_pool(&[data_message("Present", &present, Some("present"))]);
    assert!(matches!(
        schema::data_schemas_in(&pool),
        Err(Error::PresentKind { field }) if field == "test.v1.Present.a"
    ));
    let positive = [flagged_field(
        &numbered("a", 1, Type::Bool, None),
        &[POSITIVE_OPTION],
    )];
    let pool = data_pool(&[data_message("Positive", &positive, Some("positive"))]);
    assert!(matches!(
        schema::data_schemas_in(&pool),
        Err(Error::PositiveKind { .. })
    ));
}

#[test]
fn a_string_rule_on_a_non_string_or_beside_multiline_is_refused() {
    let number = [flagged_field(
        &numbered("a", 1, Type::Uint32, None),
        &[STRING_RULE_OPTION],
    )];
    let pool = data_pool(&[data_message("Number", &number, Some("number"))]);
    assert!(matches!(
        schema::data_schemas_in(&pool),
        Err(Error::StringRuleKind { field }) if field == "test.v1.Number.a"
    ));
    let both = [flagged_field(
        &numbered("a", 1, Type::String, None),
        &[STRING_RULE_OPTION, MULTILINE_OPTION],
    )];
    let pool = data_pool(&[data_message("Both", &both, Some("both"))]);
    assert!(matches!(
        schema::data_schemas_in(&pool),
        Err(Error::StringRuleMultiline { field }) if field == "test.v1.Both.a"
    ));
}

#[test]
fn an_unknown_string_rule_is_refused() {
    use prost::encoding::{WireType, encode_key, encode_varint};
    let mut options = Vec::new();
    encode_key(STRING_RULE_OPTION, WireType::Varint, &mut options);
    encode_varint(7, &mut options);
    let mut unknown = prost::Message::encode_to_vec(&numbered("a", 1, Type::String, None));
    append_message(&mut unknown, 8, &options);
    let pool = data_pool(&[data_message("Unknown", &[unknown], Some("unknown"))]);
    assert!(matches!(
        schema::data_schemas_in(&pool),
        Err(Error::StringRuleUnknown { field, rule: 7 }) if field == "test.v1.Unknown.a"
    ));
}

#[test]
fn a_uint64_field_is_refused_in_proto_json() {
    let big = [flagged_field(
        &numbered("a", 1, Type::Uint64, None),
        &[POSITIVE_OPTION],
    )];
    let pool = data_pool(&[data_message("Big", &big, None)]);
    let descriptor = pool
        .get_message_by_name("test.v1.Big")
        .expect("the message exists");
    assert!(matches!(
        schema::message_schema(&descriptor),
        Err(Error::UnsupportedKind { kind: "uint64", .. })
    ));
}

/// The numbers of the `artefact_data`, `artefact_without_frontmatter` and
/// `artefact_data_only` enum value options.
const ARTEFACT_DATA_OPTION: u32 = 50101;
const WITHOUT_FRONTMATTER_OPTION: u32 = 50102;
const DATA_ONLY_OPTION: u32 = 50103;

/// The options of one hand-made `ArtefactKind` value.
#[derive(Clone, Copy)]
struct KindOptions {
    data: Option<&'static str>,
    without_frontmatter: bool,
    data_only: bool,
}

/// A pool of its own holding `descriptor.proto` and a stand-in
/// `mintswarm.runner.v1` package: the three kind options, a `StageResult`
/// header with `artefact`, `outputs` and `round`, a `Data` message with a
/// `line` and an `items` field, and an `ArtefactKind` whose values `ONE`,
/// `TWO`, … carry `kinds`' options, encoded by hand because `prost_types`
/// options drop extensions.
fn kinds_pool(kinds: &[KindOptions]) -> DescriptorPool {
    use prost::encoding::{WireType, encode_key, encode_varint};
    let crate_pool = mintswarm_proto::descriptor_pool().expect("the crate's pool decodes");
    let descriptor = crate_pool
        .get_file_by_name("google/protobuf/descriptor.proto")
        .expect("the crate's pool holds descriptor.proto");
    let extension = |name: &str, number: i32, kind: Type| FieldDescriptorProto {
        extendee: Some(".google.protobuf.EnumValueOptions".to_owned()),
        ..numbered(name, number, kind, None)
    };
    let mut items = numbered("items", 2, Type::String, None);
    items.label = Some(Label::Repeated.into());
    let file = FileDescriptorProto {
        name: Some("test/v1/kinds.proto".to_owned()),
        package: Some("mintswarm.runner.v1".to_owned()),
        syntax: Some("proto3".to_owned()),
        dependency: vec!["google/protobuf/descriptor.proto".to_owned()],
        extension: vec![
            extension("artefact_data", 50101, Type::String),
            extension("artefact_without_frontmatter", 50102, Type::Bool),
            extension("artefact_data_only", 50103, Type::Bool),
        ],
        message_type: vec![
            message(
                "StageResult",
                vec![
                    numbered(
                        "artefact",
                        1,
                        Type::Enum,
                        Some(".mintswarm.runner.v1.ArtefactKind"),
                    ),
                    numbered("outputs", 2, Type::String, None),
                    numbered("round", 3, Type::Uint32, None),
                ],
                &[],
            ),
            message(
                "Data",
                vec![numbered("line", 1, Type::String, None), items],
                &[],
            ),
        ],
        ..FileDescriptorProto::default()
    };
    let value = |name: &str, number: i32| {
        prost::Message::encode_to_vec(&EnumValueDescriptorProto {
            name: Some(name.to_owned()),
            number: Some(number),
            ..EnumValueDescriptorProto::default()
        })
    };
    let mut kind_enum = prost::Message::encode_to_vec(&EnumDescriptorProto {
        name: Some("ArtefactKind".to_owned()),
        ..EnumDescriptorProto::default()
    });
    append_message(&mut kind_enum, 2, &value("ARTEFACT_KIND_UNSPECIFIED", 0));
    let names = ["ONE", "TWO", "THREE"];
    for (index, (options, name)) in kinds.iter().zip(names).enumerate() {
        let mut encoded = Vec::new();
        if let Some(data) = options.data {
            encode_key(
                ARTEFACT_DATA_OPTION,
                WireType::LengthDelimited,
                &mut encoded,
            );
            encode_varint(data.len() as u64, &mut encoded);
            encoded.extend_from_slice(data.as_bytes());
        }
        for (set, number) in [
            (options.without_frontmatter, WITHOUT_FRONTMATTER_OPTION),
            (options.data_only, DATA_ONLY_OPTION),
        ] {
            if set {
                encode_key(number, WireType::Varint, &mut encoded);
                encode_varint(1, &mut encoded);
            }
        }
        let number = i32::try_from(index + 1).expect("a small number");
        let mut bytes = value(&format!("ARTEFACT_KIND_{name}"), number);
        if !encoded.is_empty() {
            append_message(&mut bytes, 3, &encoded);
        }
        append_message(&mut kind_enum, 2, &bytes);
    }
    let mut bytes = prost::Message::encode_to_vec(&file);
    append_message(&mut bytes, 5, &kind_enum);
    let mut pool = DescriptorPool::new();
    pool.add_file_descriptor_proto(descriptor.file_descriptor_proto().clone())
        .expect("descriptor.proto builds");
    pool.decode_file_descriptor_proto(bytes.as_slice())
        .expect("the test file builds");
    pool
}

/// The options of a kind with the data message `Data`, data-only or not.
const fn with_data(data_only: bool) -> KindOptions {
    KindOptions {
        data: Some("mintswarm.runner.v1.Data"),
        without_frontmatter: false,
        data_only,
    }
}

#[test]
fn a_data_only_kind_schema_is_its_data_message_alone() {
    let pool = kinds_pool(&[with_data(true), with_data(false)]);
    let files = schema::frontmatter_schemas_in(&pool).expect("the schemas generate");
    let names: Vec<&str> = files.iter().map(|file| file.file_name.as_str()).collect();
    assert_eq!(names, ["one.schema.json", "two.schema.json"]);
    let one: Value = serde_json::from_str(&files[0].text).expect("the schema is JSON");
    let keys: BTreeSet<&str> = one["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, BTreeSet::from(["items", "line"]));
    assert_eq!(one["required"], serde_json::json!(["line"]));
    assert_eq!(one["additionalProperties"], false);
    let two: Value = serde_json::from_str(&files[1].text).expect("the schema is JSON");
    assert_eq!(
        two["properties"]["artefact"],
        serde_json::json!({ "type": "string", "enum": ["two"] })
    );
    assert!(two["properties"].get("line").is_some());
}

#[test]
fn the_data_only_option_without_data_or_without_frontmatter_is_refused() {
    let refused = [
        KindOptions {
            data: None,
            without_frontmatter: false,
            data_only: true,
        },
        KindOptions {
            data: None,
            without_frontmatter: true,
            data_only: true,
        },
        KindOptions {
            without_frontmatter: true,
            ..with_data(true)
        },
    ];
    for options in refused {
        let pool = kinds_pool(&[with_data(false), options]);
        assert!(matches!(
            schema::frontmatter_schemas_in(&pool),
            Err(Error::DataOnlyOptions { kind }) if kind == "ARTEFACT_KIND_TWO"
        ));
    }
}
