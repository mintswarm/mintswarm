//! JSON Schemas generated from the compiled descriptors (design §12.4,
//! "Generated, never maintained by hand"): the stage result's (the frontmatter
//! header plus the outputs and round the saver fills),
//! [`stage_result_schema`], committed at [`STAGE_RESULT_SCHEMA`], each
//! artefact kind's frontmatter schema, [`frontmatter_schemas`], committed under
//! [`FRONTMATTER_SCHEMAS`], and each data shape's schema, [`data_schemas`],
//! committed under [`DATA_SCHEMAS`].
//!
//! The walker reads every property and enum value from the descriptors, so
//! nothing here names a field but the two saver-filled [`SAVER_FIELDS`]. It
//! writes only a small keyword subset: `type`, `enum`, `properties`,
//! `additionalProperties` (always `false`), `items`, `minimum` and `maximum`,
//! and in the [`Naming::Serde`] mode also `required`, `pattern` and
//! `minLength`. An `int32`, `sint32` or `sfixed32` is an integer from
//! `i32::MIN` to `i32::MAX`, a
//! `uint32` or `fixed32` is an integer from 0 to `u32::MAX`, and in
//! [`Naming::Serde`] only a `uint64` or `fixed64` is one from 0 to
//! `u64::MAX`; either starts from 1 when the field is marked with the
//! [`POSITIVE`] option. Enums list their value names without the zero value.
//! Field kinds the subset cannot say exactly, such as maps, real oneofs,
//! well-known types, signed 64-bit integers, 64-bit integers in
//! [`Naming::ProtoJson`] (which writes them as strings), floats and bytes,
//! enums with negative values, and recursive messages are refused with an
//! [`Error`], so a proto change that needs more keywords fails generation
//! instead of drifting.
//!
//! Two more field options shape the [`Naming::Serde`] output: a string marked
//! [`MULTILINE`] has no [`SINGLE_LINE`] pattern, and a repeated or message
//! field marked [`PRESENT`] is required and refuses `null`. Generation fails
//! for [`MULTILINE`] on a field that is not a string and for [`PRESENT`] on a
//! scalar field.
//!
//! The string and null rules of a data message are properties of the message,
//! written the same by every [`Naming::Serde`] walk, whether its fields sit
//! beside the header in [`frontmatter_schema`] or alone in [`data_schemas_in`].
//! A string field's [`STRING_RULE`] option writes `line` as the [`LINE`]
//! pattern and `text` as `minLength: 1` without a pattern; generation fails for
//! the option on a field that is not a string ([`Error::StringRuleKind`]) and
//! for a non-default rule beside [`MULTILINE`] ([`Error::StringRuleMultiline`]),
//! and an unknown rule number fails it too ([`Error::StringRuleUnknown`]).
//! A message marked [`NEVER_NULL`] gives each of its repeated fields an array
//! type without `null`, still not required. The frontmatter reader applies
//! the same rules from the table `crates/domain/build.rs` generates from the
//! same options.
//!
//! One case leaves the subset: a repeated field whose message carries the
//! [`EXTERNAL_SCHEMA`] option gets `{"$ref": <the option's value>}` as its item
//! schema, a reference relative to [`FRONTMATTER_SCHEMAS`] into a schema that
//! another source defines, such as the glossary schema's `Entry`. Generation
//! fails for a singular field of such a message, for such a message with
//! fields, and for an empty value ([`Error::ExternalSchema`]).
//!
//! The two [`Naming`] modes:
//!
//! - [`Naming::ProtoJson`], the stage result's: the proto3 JSON mapping's
//!   output shape. Keys are the lowerCamel JSON names, enum values their full
//!   names, a proto3 `optional` field is its plain type, and no message has a
//!   `required` list.
//! - [`Naming::Serde`], the frontmatter's, as the domain types serialise: keys
//!   are the proto field names (snake_case), an enum value is its name after
//!   the `<ENUM_NAME>_` prefix in lower case, and a string field carries the
//!   [`SINGLE_LINE`] pattern unless it is [`MULTILINE`] or its
//!   [`STRING_RULE`] says otherwise. A singular field that is neither a
//!   message nor proto3 `optional` is `required`, and so is a [`PRESENT`] one;
//!   any other repeated, message or proto3 `optional` field may be absent or
//!   `null`, but a repeated field of a [`NEVER_NULL`] message never `null`.
//!
//! A kind's frontmatter schema holds the header, every `StageResult` field but
//! the [`SAVER_FIELDS`], and the fields of the message its `artefact_data`
//! option names, all at the top level, with any other key refused and the
//! header's `artefact` field accepting only the kind's own name. A kind with
//! `artefact_without_frontmatter` gets no schema. A data-only kind, one with
//! `artefact_data_only`, has no header: its schema is the message its
//! `artefact_data` option names alone, a closed object in [`Naming::Serde`]
//! with no `artefact` key, and generation fails for the option without
//! `artefact_data` or beside `artefact_without_frontmatter`
//! ([`Error::DataOnlyOptions`]).
//!
//! A data shape is a message carrying the [`DATA_KIND`] option: its schema is
//! the message alone, a closed object in [`Naming::Serde`], committed as
//! `<data_kind>.schema.json` under [`DATA_SCHEMAS`].

use std::collections::BTreeMap;

use prost::Name as _;
use prost_reflect::{
    DescriptorPool, EnumDescriptor, EnumValueDescriptor, FieldDescriptor, Kind, MessageDescriptor,
};
use serde::ser::{Serialize, SerializeMap as _, SerializeSeq as _, Serializer};
use serde_json::{Map, Value, json};

use crate::runner::v1::StageResult;

/// Where the `StageResult` schema is committed, relative to the workspace root.
pub const STAGE_RESULT_SCHEMA: &str = "api/schemas/runner/v1/stage_result.schema.json";

/// The directory the frontmatter schemas are committed in, relative to the
/// workspace root: one `<kind>.schema.json` per kind with frontmatter.
pub const FRONTMATTER_SCHEMAS: &str = "api/schemas/runner/v1/frontmatter";

/// The directory the data-shape schemas are committed in, relative to the
/// workspace root: one `<data_kind>.schema.json` per message carrying the
/// [`DATA_KIND`] option.
pub const DATA_SCHEMAS: &str = "api/schemas/runner/v1/data";

/// The `StageResult` fields the saver fills, which the frontmatter header
/// leaves out. Generation fails when one is not a `StageResult` field.
pub const SAVER_FIELDS: [&str; 2] = ["outputs", "round"];

/// The pattern of a string in [`Naming::Serde`] with the default
/// [`STRING_RULE`] and not [`MULTILINE`]: no line break.
pub const SINGLE_LINE: &str = "^[^\r\n]*$";

/// The pattern of a string whose [`STRING_RULE`] is `line`: not empty, and no
/// line feed, the rule of the glossary's `Line`.
pub const LINE: &str = r"^[^\n]+$";

/// The full name of the enum of the artefact kinds.
const ARTEFACT_KIND: &str = "mintswarm.runner.v1.ArtefactKind";

/// The full name of the option naming a kind's data message.
const ARTEFACT_DATA: &str = "mintswarm.runner.v1.artefact_data";

/// The full name of the option marking a kind without frontmatter.
const WITHOUT_FRONTMATTER: &str = "mintswarm.runner.v1.artefact_without_frontmatter";

/// The full name of the option marking a data-only kind, whose document is its
/// data message alone.
const DATA_ONLY: &str = "mintswarm.runner.v1.artefact_data_only";

/// The full name of the option marking an unsigned integer field whose values
/// are positive.
const POSITIVE: &str = "mintswarm.runner.v1.positive";

/// The full name of the option marking a string field whose values may span
/// lines.
const MULTILINE: &str = "mintswarm.runner.v1.multiline";

/// The full name of the option marking a repeated or message field that must
/// be present.
const PRESENT: &str = "mintswarm.runner.v1.present";

/// The full name of the option setting a string field's rule: single line by
/// default, `line` or `text`.
const STRING_RULE: &str = "mintswarm.runner.v1.string_rule";

/// The `StringRule` number of `line`: not empty, and no line feed.
const STRING_RULE_LINE: i32 = 1;

/// The `StringRule` number of `text`: not empty, and may span lines.
const STRING_RULE_TEXT: i32 = 2;

/// The full name of the option marking a message whose repeated fields may be
/// absent but are never `null`.
const NEVER_NULL: &str = "mintswarm.runner.v1.never_null";

/// The full name of the option naming the data shape a message is.
const DATA_KIND: &str = "mintswarm.runner.v1.data_kind";

/// The full name of the option pointing a placeholder message to a schema
/// defined outside the proto files.
const EXTERNAL_SCHEMA: &str = "mintswarm.runner.v1.external_schema";

/// The package of the well-known types, which the subset cannot describe.
const WELL_KNOWN_PACKAGE: &str = "google.protobuf";

/// Why a schema could not be generated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The descriptor set does not decode, or lacks the message.
    DescriptorsMissing(String),
    /// A field has a kind the keyword subset does not map.
    UnsupportedKind {
        /// The field's full name.
        field: String,
        /// The kind, for example `int64` or `map`.
        kind: &'static str,
    },
    /// A message contains itself, so it cannot be inlined.
    Recursion {
        /// The full name of the message met again.
        message: String,
    },
    /// A [`SAVER_FIELDS`] entry is not a field of the header message.
    SaverFieldMissing {
        /// The missing field's name.
        field: String,
    },
    /// A data field is named like a field of the header message.
    HeaderClash {
        /// The data field's full name.
        field: String,
    },
    /// A kind's `artefact_data` names no message in the pool.
    DataMessageMissing {
        /// The kind's value name.
        kind: String,
        /// The name the option holds.
        message: String,
    },
    /// An enum value does not start with its enum's `<ENUM_NAME>_` prefix,
    /// so it has no serde name.
    EnumPrefix {
        /// The value's name.
        value: String,
    },
    /// The header has not exactly one singular field of the kind's enum type
    /// to pin.
    ArtefactField {
        /// The header message's full name.
        header: String,
    },
    /// A kind sets both `artefact_data` and `artefact_without_frontmatter`.
    ConflictingOptions {
        /// The kind's value name.
        kind: String,
    },
    /// A kind sets `artefact_data_only` without `artefact_data`, or together
    /// with `artefact_without_frontmatter`.
    DataOnlyOptions {
        /// The kind's value name.
        kind: String,
    },
    /// A field that is not a `uint32`, `fixed32`, `uint64` or `fixed64`
    /// carries the [`POSITIVE`] option.
    PositiveKind {
        /// The field's full name.
        field: String,
    },
    /// A field that is not a string carries the [`MULTILINE`] option.
    MultilineKind {
        /// The field's full name.
        field: String,
    },
    /// A scalar field carries the [`PRESENT`] option.
    PresentKind {
        /// The field's full name.
        field: String,
    },
    /// A field that is not a string carries the [`STRING_RULE`] option.
    StringRuleKind {
        /// The field's full name.
        field: String,
    },
    /// A field carries a [`STRING_RULE`] number that is no known rule.
    StringRuleUnknown {
        /// The field's full name.
        field: String,
        /// The option's number.
        rule: i32,
    },
    /// A field carries a non-default [`STRING_RULE`] and the [`MULTILINE`]
    /// option.
    StringRuleMultiline {
        /// The field's full name.
        field: String,
    },
    /// A message's [`DATA_KIND`] option is empty, or another message carries
    /// the same name.
    DataKind {
        /// The message's full name.
        message: String,
        /// The option's value.
        kind: String,
    },
    /// A message carrying the [`EXTERNAL_SCHEMA`] option is used in a way
    /// the generator cannot reference.
    ExternalSchema {
        /// The full name of the field, or of the message for a problem of
        /// the message itself.
        at: String,
        /// What is wrong.
        problem: ExternalSchemaProblem,
    },
}

/// Why a message carrying the [`EXTERNAL_SCHEMA`] option cannot be
/// referenced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalSchemaProblem {
    /// A singular field has the message as its type; only a repeated field's
    /// items are referenced.
    Singular,
    /// The message has fields, which the reference would ignore.
    HasFields,
    /// The option's value is empty.
    Empty,
}

impl std::fmt::Display for ExternalSchemaProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Singular => "is a singular field of a message with an external schema",
            Self::HasFields => "has an external schema but declares fields",
            Self::Empty => "has an empty external schema",
        })
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DescriptorsMissing(detail) => write!(f, "descriptors missing: {detail}"),
            Self::UnsupportedKind { field, kind } => {
                write!(
                    f,
                    "{field} has kind {kind}, which the schema subset does not map"
                )
            }
            Self::Recursion { message } => {
                write!(f, "{message} contains itself and cannot be inlined")
            }
            Self::SaverFieldMissing { field } => {
                write!(f, "the saver-filled field {field} is not in the header")
            }
            Self::HeaderClash { field } => {
                write!(f, "{field} is named like a header field")
            }
            Self::DataMessageMissing { kind, message } => {
                write!(f, "{kind}: the data message {message} is not defined")
            }
            Self::EnumPrefix { value } => {
                write!(f, "{value} does not start with its enum's prefix")
            }
            Self::ArtefactField { header } => write!(
                f,
                "{header} has not exactly one singular field of the artefact kind enum"
            ),
            Self::ConflictingOptions { kind } => write!(
                f,
                "{kind} sets both artefact_data and artefact_without_frontmatter"
            ),
            Self::DataOnlyOptions { kind } => write!(
                f,
                "{kind} sets artefact_data_only without artefact_data or with \
                 artefact_without_frontmatter"
            ),
            Self::PositiveKind { field } => write!(
                f,
                "{field} is marked positive but is not a uint32, fixed32, uint64 or fixed64"
            ),
            Self::MultilineKind { field } => {
                write!(f, "{field} is marked multiline but is not a string")
            }
            Self::PresentKind { field } => write!(
                f,
                "{field} is marked present but is neither repeated nor a message"
            ),
            Self::StringRuleKind { field } => {
                write!(f, "{field} has a string rule but is not a string")
            }
            Self::StringRuleUnknown { field, rule } => {
                write!(f, "{field} has the unknown string rule {rule}")
            }
            Self::StringRuleMultiline { field } => {
                write!(f, "{field} has a string rule and is marked multiline")
            }
            Self::DataKind { message, kind } if kind.is_empty() => {
                write!(f, "{message} has an empty data kind")
            }
            Self::DataKind { message, kind } => {
                write!(f, "{message} repeats the data kind {kind}")
            }
            Self::ExternalSchema { at, problem } => write!(f, "{at} {problem}"),
        }
    }
}

impl std::error::Error for Error {}

/// The schema of `mintswarm.runner.v1.StageResult`, pretty-printed with sorted
/// keys and a trailing newline: the committed file's exact text.
pub fn stage_result_schema() -> Result<String, Error> {
    let pool = crate::json::pool().map_err(Error::DescriptorsMissing)?;
    let name = StageResult::full_name();
    let message = pool
        .get_message_by_name(&name)
        .ok_or_else(|| Error::DescriptorsMissing(format!("no descriptor for {name}")))?;
    pretty(&message_schema(&message)?)
}

/// One generated schema file of a directory: a kind's frontmatter schema, or a
/// data shape's schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaFile {
    /// The kind's serde name, for example `plan`, or the data shape's
    /// [`DATA_KIND`], for example `pull_request`.
    pub kind: String,
    /// The schema's file name in [`FRONTMATTER_SCHEMAS`] or [`DATA_SCHEMAS`],
    /// `<kind>.schema.json`.
    pub file_name: String,
    /// The schema, pretty-printed with sorted keys and a trailing newline.
    pub text: String,
}

/// The frontmatter schema of every `ArtefactKind` value with frontmatter, in
/// the order of the values: the header from `StageResult` and the fields of
/// the message the value's `artefact_data` names, or, for a data-only kind,
/// that message alone, with no header.
pub fn frontmatter_schemas() -> Result<Vec<SchemaFile>, Error> {
    let pool = crate::json::pool().map_err(Error::DescriptorsMissing)?;
    frontmatter_schemas_in(pool)
}

/// [`frontmatter_schemas`] over `pool`: a data-only kind's schema is its data
/// message alone, a closed object in [`Naming::Serde`] with no header.
///
/// # Errors
///
/// [`Error::ConflictingOptions`] for a kind with both `artefact_data` and
/// `artefact_without_frontmatter`, [`Error::DataOnlyOptions`] for a kind with
/// `artefact_data_only` without `artefact_data` or beside
/// `artefact_without_frontmatter`, [`Error::DataMessageMissing`] for a data
/// message the pool lacks, and the walker's errors for the fields.
pub fn frontmatter_schemas_in(pool: &DescriptorPool) -> Result<Vec<SchemaFile>, Error> {
    let missing = |name: &str| Error::DescriptorsMissing(format!("no descriptor for {name}"));
    let name = StageResult::full_name();
    let header = pool
        .get_message_by_name(&name)
        .ok_or_else(|| missing(&name))?;
    let kinds = pool
        .get_enum_by_name(ARTEFACT_KIND)
        .ok_or_else(|| missing(ARTEFACT_KIND))?;
    let data_option = pool
        .get_extension_by_name(ARTEFACT_DATA)
        .ok_or_else(|| missing(ARTEFACT_DATA))?;
    let without_option = pool
        .get_extension_by_name(WITHOUT_FRONTMATTER)
        .ok_or_else(|| missing(WITHOUT_FRONTMATTER))?;
    let data_only_option = pool.get_extension_by_name(DATA_ONLY);

    let mut schemas = Vec::new();
    for kind in kinds.values().filter(|value| value.number() != 0) {
        let options = kind.options();
        let data = options
            .has_extension(&data_option)
            .then(|| {
                options
                    .get_extension(&data_option)
                    .as_str()
                    .map(str::to_owned)
            })
            .flatten();
        let without = options.has_extension(&without_option)
            && options.get_extension(&without_option).as_bool() == Some(true);
        let data_only = data_only_option.as_ref().is_some_and(|option| {
            options.has_extension(option) && options.get_extension(option).as_bool() == Some(true)
        });
        if data_only && (data.is_none() || without) {
            return Err(Error::DataOnlyOptions {
                kind: kind.name().to_owned(),
            });
        }
        let data = match (data, without) {
            (Some(_), true) => {
                return Err(Error::ConflictingOptions {
                    kind: kind.name().to_owned(),
                });
            }
            (None, true) => continue,
            (None, false) => None,
            (Some(message), false) => {
                Some(pool.get_message_by_name(&message).ok_or_else(|| {
                    Error::DataMessageMissing {
                        kind: kind.name().to_owned(),
                        message,
                    }
                })?)
            }
        };
        let serde = serde_name(&kind)?;
        let text = match data {
            Some(data) if data_only => {
                pretty(&walk_message(&data, Naming::Serde, &mut Vec::new())?)?
            }
            data => frontmatter_schema(&header, &kind, data.as_ref())?,
        };
        schemas.push(SchemaFile {
            file_name: format!("{serde}.schema.json"),
            text,
            kind: serde,
        });
    }
    Ok(schemas)
}

/// The schema of every message carrying the [`DATA_KIND`] option, sorted by
/// the option's value.
pub fn data_schemas() -> Result<Vec<SchemaFile>, Error> {
    let pool = crate::json::pool().map_err(Error::DescriptorsMissing)?;
    data_schemas_in(pool)
}

/// [`data_schemas`] over `pool`: one closed object schema in
/// [`Naming::Serde`] per message carrying the [`DATA_KIND`] option, sorted by
/// the option's value. A pool that does not define the option has none.
///
/// # Errors
///
/// [`Error::DataKind`] for an empty value and for a value two messages carry,
/// and the walker's errors for the fields.
pub fn data_schemas_in(pool: &DescriptorPool) -> Result<Vec<SchemaFile>, Error> {
    let Some(option) = pool.get_extension_by_name(DATA_KIND) else {
        return Ok(Vec::new());
    };
    let mut shapes: BTreeMap<String, MessageDescriptor> = BTreeMap::new();
    for message in pool.all_messages() {
        let options = message.options();
        if !options.has_extension(&option) {
            continue;
        }
        let kind = options
            .get_extension(&option)
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if kind.is_empty() || shapes.contains_key(&kind) {
            return Err(Error::DataKind {
                message: message.full_name().to_owned(),
                kind,
            });
        }
        shapes.insert(kind, message);
    }
    shapes
        .into_iter()
        .map(|(kind, message)| {
            Ok(SchemaFile {
                file_name: format!("{kind}.schema.json"),
                text: pretty(&walk_message(&message, Naming::Serde, &mut Vec::new())?)?,
                kind,
            })
        })
        .collect()
}

/// The frontmatter schema of `kind`, pretty-printed with sorted keys and a
/// trailing newline: `header`'s fields but the [`SAVER_FIELDS`], with its one
/// singular field of `kind`'s enum type accepting only `kind`'s serde name,
/// and `data`'s fields, all in [`Naming::Serde`] at the top level.
///
/// # Errors
///
/// [`Error::SaverFieldMissing`] when `header` lacks a saver field,
/// [`Error::HeaderClash`] when a `data` field is named like any `header`
/// field, [`Error::ArtefactField`] when `header` has not exactly one field to
/// pin, and the walker's errors for the fields themselves.
pub fn frontmatter_schema(
    header: &MessageDescriptor,
    kind: &EnumValueDescriptor,
    data: Option<&MessageDescriptor>,
) -> Result<String, Error> {
    for field in SAVER_FIELDS {
        if header.get_field_by_name(field).is_none() {
            return Err(Error::SaverFieldMissing {
                field: field.to_owned(),
            });
        }
    }
    let header_fields: Vec<FieldDescriptor> = header
        .fields()
        .filter(|field| !SAVER_FIELDS.contains(&field.name()))
        .collect();
    let kind_enum = kind.parent_enum();
    let pinned: Vec<&FieldDescriptor> = header_fields
        .iter()
        .filter(|field| {
            !field.is_list() && matches!(field.kind(), Kind::Enum(ref e) if e == kind_enum)
        })
        .collect();
    let [artefact] = pinned.as_slice() else {
        return Err(Error::ArtefactField {
            header: header.full_name().to_owned(),
        });
    };
    let artefact = artefact.name().to_owned();
    let data_fields: Vec<FieldDescriptor> = data.map(|d| d.fields().collect()).unwrap_or_default();
    if let Some(clash) = data_fields
        .iter()
        .find(|field| header.get_field_by_name(field.name()).is_some())
    {
        return Err(Error::HeaderClash {
            field: clash.full_name().to_owned(),
        });
    }

    let mut stack = vec![header.full_name().to_owned()];
    if let Some(data) = data {
        stack.push(data.full_name().to_owned());
    }
    let fields = header_fields.into_iter().chain(data_fields);
    let mut schema = object_schema(fields, Naming::Serde, &mut stack)?;
    schema["properties"][&artefact] = json!({
        "type": "string",
        "enum": [serde_name(kind)?],
    });
    pretty(&schema)
}

/// `schema` pretty-printed with sorted keys and a trailing newline.
fn pretty(schema: &Value) -> Result<String, Error> {
    let mut text = serde_json::to_string_pretty(&Sorted(schema))
        .map_err(|error| Error::DescriptorsMissing(error.to_string()))?;
    text.push('\n');
    Ok(text)
}

/// How the walker names keys and enum values; see the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Naming {
    /// The proto3 JSON mapping: lowerCamel keys and full enum value names.
    ProtoJson,
    /// The domain's serde names: snake_case keys and lower-case enum values
    /// after their prefix, with `required`, `null`, [`SINGLE_LINE`] and 64-bit
    /// integers.
    Serde,
}

/// The `<ENUM_NAME>_` prefix of `descriptor`'s values: its name in upper snake
/// case, for example `QUESTION_KIND_` for `QuestionKind`.
pub(crate) fn enum_prefix(descriptor: &EnumDescriptor) -> String {
    let mut prefix = String::new();
    for (index, c) in descriptor.name().chars().enumerate() {
        if c.is_ascii_uppercase() && index > 0 {
            prefix.push('_');
        }
        prefix.push(c.to_ascii_uppercase());
    }
    prefix.push('_');
    prefix
}

/// The serde name of `value`: its name after its enum's prefix, in lower case.
pub(crate) fn serde_name(value: &EnumValueDescriptor) -> Result<String, Error> {
    value
        .name()
        .strip_prefix(&enum_prefix(value.parent_enum()))
        .filter(|rest| !rest.is_empty())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| Error::EnumPrefix {
            value: value.name().to_owned(),
        })
}

/// Serialises a [`Value`] with every object's keys sorted, whether or not
/// serde_json's `preserve_order` feature is on somewhere in the build.
struct Sorted<'a>(&'a Value);

impl Serialize for Sorted<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(object) => {
                let sorted: BTreeMap<&String, &Value> = object.iter().collect();
                let mut map = serializer.serialize_map(Some(sorted.len()))?;
                for (key, value) in sorted {
                    map.serialize_entry(key, &Sorted(value))?;
                }
                map.end()
            }
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&Sorted(item))?;
                }
                seq.end()
            }
            other => other.serialize(serializer),
        }
    }
}

/// The schema of `message`'s proto3 JSON form, with nested messages inlined.
pub fn message_schema(message: &MessageDescriptor) -> Result<Value, Error> {
    walk_message(message, Naming::ProtoJson, &mut Vec::new())
}

/// The schema of `message`; `stack` holds the messages being walked.
fn walk_message(
    message: &MessageDescriptor,
    naming: Naming,
    stack: &mut Vec<String>,
) -> Result<Value, Error> {
    let name = message.full_name().to_owned();
    if stack.contains(&name) {
        return Err(Error::Recursion { message: name });
    }
    stack.push(name);
    let schema = object_schema(message.fields(), naming, stack)?;
    stack.pop();
    Ok(schema)
}

/// The closed object schema of `fields`, with a sorted `required` list in
/// [`Naming::Serde`] when any field is required.
fn object_schema(
    fields: impl Iterator<Item = FieldDescriptor>,
    naming: Naming,
    stack: &mut Vec<String>,
) -> Result<Value, Error> {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for field in fields {
        let key = match naming {
            Naming::ProtoJson => field.json_name(),
            Naming::Serde => field.name(),
        };
        if naming == Naming::Serde && is_required(&field) {
            required.push(key.to_owned());
        }
        properties.insert(key.to_owned(), field_schema(&field, naming, stack)?);
    }
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": properties,
    });
    if !required.is_empty() {
        required.sort();
        schema["required"] = json!(required);
    }
    Ok(schema)
}

/// Whether `field` is `required` in [`Naming::Serde`]: a [`PRESENT`] field,
/// or a singular field that is neither a message nor proto3 `optional`.
pub(crate) fn is_required(field: &FieldDescriptor) -> bool {
    flag(field, PRESENT) || !may_be_absent(field)
}

/// Whether `field` may be `null` in [`Naming::Serde`]: a repeated, message or
/// proto3 `optional` field that is not [`PRESENT`], and not a repeated field of
/// a [`NEVER_NULL`] message.
fn nullable(field: &FieldDescriptor) -> bool {
    let never_null = field.is_list() && message_flag(field.parent_message(), NEVER_NULL);
    !(flag(field, PRESENT) || never_null) && may_be_absent(field)
}

/// Whether `field` is a repeated, message or proto3 `optional` field, which
/// may be absent unless it is [`PRESENT`].
fn may_be_absent(field: &FieldDescriptor) -> bool {
    field.is_list()
        || matches!(field.kind(), Kind::Message(_))
        || field
            .containing_oneof()
            .is_some_and(|oneof| oneof.is_synthetic())
}

/// Whether `message` carries the bool message option `name` set to true. A
/// pool that does not define the option has no such messages.
fn message_flag(message: &MessageDescriptor, name: &str) -> bool {
    let Some(option) = message.parent_pool().get_extension_by_name(name) else {
        return false;
    };
    let options = message.options();
    options.has_extension(&option) && options.get_extension(&option).as_bool() == Some(true)
}

/// The number of `field`'s [`STRING_RULE`] option, 0 when it is not set or
/// the pool does not define the option.
fn string_rule(field: &FieldDescriptor) -> i32 {
    let Some(option) = field.parent_pool().get_extension_by_name(STRING_RULE) else {
        return 0;
    };
    let options = field.options();
    if !options.has_extension(&option) {
        return 0;
    }
    options.get_extension(&option).as_enum_number().unwrap_or(0)
}

/// Whether `field` carries the bool field option `name` set to true. A pool
/// that does not define the option has no such fields.
fn flag(field: &FieldDescriptor, name: &str) -> bool {
    let Some(option) = field.parent_pool().get_extension_by_name(name) else {
        return false;
    };
    let options = field.options();
    options.has_extension(&option) && options.get_extension(&option).as_bool() == Some(true)
}

/// The value of `message`'s [`EXTERNAL_SCHEMA`] option, when it carries one.
/// A pool that does not define the option has no such messages.
fn external_schema(message: &MessageDescriptor) -> Option<String> {
    let option = message
        .parent_pool()
        .get_extension_by_name(EXTERNAL_SCHEMA)?;
    let options = message.options();
    options
        .has_extension(&option)
        .then(|| options.get_extension(&option).as_str().map(str::to_owned))
        .flatten()
}

/// The `$ref` item schema of `field`, whose message `descriptor` carries
/// `reference` as its [`EXTERNAL_SCHEMA`] option.
fn external_reference(
    field: &FieldDescriptor,
    descriptor: &MessageDescriptor,
    reference: String,
) -> Result<Value, Error> {
    let refused = |at: &str, problem| Error::ExternalSchema {
        at: at.to_owned(),
        problem,
    };
    if reference.is_empty() {
        return Err(refused(
            descriptor.full_name(),
            ExternalSchemaProblem::Empty,
        ));
    }
    if descriptor.fields().next().is_some() {
        return Err(refused(
            descriptor.full_name(),
            ExternalSchemaProblem::HasFields,
        ));
    }
    if !field.is_list() {
        return Err(refused(field.full_name(), ExternalSchemaProblem::Singular));
    }
    Ok(json!({ "$ref": reference }))
}

/// The schema of `field`'s value in `naming`.
fn field_schema(
    field: &FieldDescriptor,
    naming: Naming,
    stack: &mut Vec<String>,
) -> Result<Value, Error> {
    let unsupported = |kind| Error::UnsupportedKind {
        field: field.full_name().to_owned(),
        kind,
    };
    if field.is_map() {
        return Err(unsupported("map"));
    }
    if field
        .containing_oneof()
        .is_some_and(|oneof| !oneof.is_synthetic())
    {
        return Err(unsupported("oneof"));
    }
    let name = || field.full_name().to_owned();
    let positive = flag(field, POSITIVE);
    if positive
        && !matches!(
            field.kind(),
            Kind::Uint32 | Kind::Fixed32 | Kind::Uint64 | Kind::Fixed64
        )
    {
        return Err(Error::PositiveKind { field: name() });
    }
    let multiline = flag(field, MULTILINE);
    if multiline && field.kind() != Kind::String {
        return Err(Error::MultilineKind { field: name() });
    }
    if flag(field, PRESENT) && !field.is_list() && !matches!(field.kind(), Kind::Message(_)) {
        return Err(Error::PresentKind { field: name() });
    }
    let rule = string_rule(field);
    if rule != 0 && field.kind() != Kind::String {
        return Err(Error::StringRuleKind { field: name() });
    }
    if !matches!(rule, 0 | STRING_RULE_LINE | STRING_RULE_TEXT) {
        return Err(Error::StringRuleUnknown {
            field: name(),
            rule,
        });
    }
    if rule != 0 && multiline {
        return Err(Error::StringRuleMultiline { field: name() });
    }
    let single = match field.kind() {
        Kind::String => match naming {
            Naming::ProtoJson => json!({ "type": "string" }),
            Naming::Serde if multiline => json!({ "type": "string" }),
            Naming::Serde => match rule {
                STRING_RULE_LINE => json!({ "type": "string", "pattern": LINE }),
                STRING_RULE_TEXT => json!({ "type": "string", "minLength": 1 }),
                _ => json!({ "type": "string", "pattern": SINGLE_LINE }),
            },
        },
        Kind::Bool => json!({ "type": "boolean" }),
        Kind::Enum(descriptor) => {
            if descriptor.values().any(|value| value.number() < 0) {
                return Err(unsupported("negative enum value"));
            }
            let names = descriptor
                .values()
                .filter(|value| value.number() > 0)
                .map(|value| match naming {
                    Naming::ProtoJson => Ok(value.name().to_owned()),
                    Naming::Serde => serde_name(&value),
                })
                .collect::<Result<Vec<String>, Error>>()?;
            json!({ "type": "string", "enum": names })
        }
        Kind::Message(descriptor) => {
            if descriptor.package_name() == WELL_KNOWN_PACKAGE {
                return Err(unsupported("well-known type"));
            }
            match external_schema(&descriptor) {
                Some(reference) => external_reference(field, &descriptor, reference)?,
                None => walk_message(&descriptor, naming, stack)?,
            }
        }
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => {
            json!({ "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX })
        }
        Kind::Uint32 | Kind::Fixed32 => {
            let minimum = u32::from(positive);
            json!({ "type": "integer", "minimum": minimum, "maximum": u32::MAX })
        }
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => return Err(unsupported("int64")),
        Kind::Uint64 | Kind::Fixed64 => match naming {
            Naming::ProtoJson => return Err(unsupported("uint64")),
            Naming::Serde => {
                let minimum = u64::from(positive);
                json!({ "type": "integer", "minimum": minimum, "maximum": u64::MAX })
            }
        },
        Kind::Float => return Err(unsupported("float")),
        Kind::Double => return Err(unsupported("double")),
        Kind::Bytes => return Err(unsupported("bytes")),
    };
    let mut schema = if field.is_list() {
        json!({ "type": "array", "items": single })
    } else {
        single
    };
    if naming == Naming::Serde && nullable(field) {
        let kind = schema["type"].clone();
        schema["type"] = json!([kind, "null"]);
        if let Some(names) = schema.get_mut("enum").and_then(Value::as_array_mut) {
            names.push(Value::Null);
        }
    }
    Ok(schema)
}
