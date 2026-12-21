//! The serde naming of every generated message: the JSON form that stored rows
//! (presence capabilities, the heartbeat budget, the job payloads' work), the
//! stage frontmatter header and `<name>.result.json` hold, the form serde
//! writes for the hand-written domain types.
//!
//! [`to_value`] and [`from_value`] map any generated message to and from a
//! [`serde_json::Value`] by walking its descriptor in the crate's pool, and
//! [`to_text`] writes the same value as compact JSON text whose objects keep
//! the descriptor's declaration order, which a `Value` cannot hold. The walk
//! reads the same descriptors [`crate::schema`] walks, so the names cannot
//! drift from the protos. The message is transcoded to a `prost_reflect::DynamicMessage`
//! through its binary encoding, as [`crate::json`] does.
//!
//! How a message is written:
//!
//! - Every field is written under its proto field name, and every key is
//!   present.
//! - A field with presence, a proto3 `optional`, a message or a member of a
//!   oneof, is `null` when unset. Each oneof member is its own key: the set
//!   member holds its value and the others are `null`.
//! - A repeated field is an array, `[]` when empty, and a map an object keyed
//!   by its keys as strings.
//! - An enum value is its name after the `<ENUM_NAME>_` prefix, in lower case
//!   (`STEP_KIND_KEEP_ROUND` is `keep_round`). The unspecified value is never
//!   written: a singular enum field at 0 is `null`, and a 0 in a repeated
//!   field or a map is refused, as is a number the enum does not define.
//! - A `google.protobuf.Timestamp` is an RFC 3339 string, normalised to `Z`.
//! - 64-bit integers are JSON numbers, and a NaN or infinite float is `null`.
//! - `bytes` are an array of numbers from 0 to 255, and a
//!   `google.protobuf.Duration` is a message like any other.
//! - Every `mintswarm.common.v1.Secret`, at any depth, is written as
//!   `{"value": "<redacted>"}`, never its value.
//!
//! How a message is read:
//!
//! - An absent or `null` key leaves its field at the default.
//! - An unknown key is refused under [`Read::Strict`] and ignored, at every
//!   depth, under [`Read::Lenient`], as the readers of stored values do.
//! - `unspecified`, or a name the enum lacks, is refused.
//! - A value of the wrong JSON type, or an integer out of its field's range, is
//!   refused.
//! - More than one non-null member of a oneof is refused. The synthetic oneof
//!   of a proto3 `optional` is a plain optional field.
//! - A timestamp that is not RFC 3339 is refused.
//! - A value holding a set `Secret` is refused: a credential is never read
//!   from JSON.
//!
//! The output leaves the serde-named schemas' form in two places: a singular
//! enum at 0, and an unset message field marked `present`, are `null` where
//! the schemas refuse `null`.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr as _;

use prost::bytes::Bytes;
use prost::{Message, Name};
use prost_reflect::{
    DynamicMessage, EnumDescriptor, FieldDescriptor, Kind, MapKey, MessageDescriptor,
    ReflectMessage as _, Value,
};
use serde_json::Value as Json;

use crate::json;
use crate::prost_types::Timestamp;
use crate::schema::serde_name;

/// The full name of the one message written as a string.
const TIMESTAMP: &str = "google.protobuf.Timestamp";

/// How [`from_value`] treats a key that names no field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    /// An unknown key, at any depth, is refused.
    Strict,
    /// An unknown key, at any depth, is ignored; nothing else is relaxed.
    Lenient,
}

/// Why a message could not be written or read. Each variant but
/// [`Error::Descriptors`] and [`Error::Decode`] carries the JSON path of the
/// value, for example `inputs[0].sha256`, empty for the value itself.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The descriptor set does not decode, lacks the message or enum, or an
    /// enum value does not carry its enum's prefix.
    Descriptors {
        /// What is missing.
        reason: String,
    },
    /// A key names no field of its message, in a strict read.
    UnknownKey {
        /// The key's path.
        path: String,
    },
    /// A value has the wrong JSON type for its field.
    Type {
        /// The value's path.
        path: String,
        /// What the field takes, for example `a string`.
        expected: &'static str,
    },
    /// An integer is outside its field's range.
    Range {
        /// The value's path.
        path: String,
    },
    /// An enum name the enum does not define.
    Enum {
        /// The value's path.
        path: String,
        /// The name read.
        name: String,
    },
    /// An enum's unspecified value, read as `unspecified` or written inside a
    /// repeated field, a map or as a bare value.
    Unspecified {
        /// The value's path.
        path: String,
    },
    /// An enum number the enum does not define, on write.
    EnumNumber {
        /// The value's path.
        path: String,
        /// The number.
        number: i32,
    },
    /// A timestamp string that is not RFC 3339, or a timestamp out of range.
    Timestamp {
        /// The value's path.
        path: String,
    },
    /// More than one member of a oneof is set.
    Oneof {
        /// The path of the message.
        path: String,
        /// The oneof's name.
        oneof: String,
    },
    /// The value holds a `Secret`, which is never read.
    Secret {
        /// The path of the value read.
        path: String,
    },
    /// The message does not transcode to or from its generated type.
    Decode {
        /// The decoder's reason.
        reason: String,
    },
}

/// The path as printed: the value itself when empty.
fn shown(path: &str) -> &str {
    if path.is_empty() { "the value" } else { path }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Descriptors { reason } => write!(f, "descriptors: {reason}"),
            Self::UnknownKey { path } => write!(f, "{path}: no such field"),
            Self::Type { path, expected } => write!(f, "{}: expected {expected}", shown(path)),
            Self::Range { path } => write!(f, "{}: out of range", shown(path)),
            Self::Enum { path, name } => write!(f, "{}: no enum value {name:?}", shown(path)),
            Self::Unspecified { path } => {
                write!(f, "{}: the unspecified enum value", shown(path))
            }
            Self::EnumNumber { path, number } => {
                write!(f, "{}: no enum value numbered {number}", shown(path))
            }
            Self::Timestamp { path } => write!(f, "{}: not an RFC 3339 timestamp", shown(path)),
            Self::Oneof { path, oneof } => {
                write!(f, "{}: more than one member of {oneof} is set", shown(path))
            }
            Self::Secret { path } => {
                write!(f, "{}: a Secret is never read from JSON", shown(path))
            }
            Self::Decode { reason } => write!(f, "the message does not transcode: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

/// `path` with the key `key` appended.
fn key_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// `path` with the index `index` appended.
fn index_path(path: &str, index: usize) -> String {
    format!("{path}[{index}]")
}

/// The descriptor of the enum named `full_name`.
fn enum_descriptor(full_name: &str) -> Result<EnumDescriptor, Error> {
    json::pool()
        .map_err(|reason| Error::Descriptors { reason })?
        .get_enum_by_name(full_name)
        .ok_or_else(|| Error::Descriptors {
            reason: format!("no descriptor for {full_name}"),
        })
}

/// Writes `message` in serde naming, with every `Secret` redacted.
///
/// # Errors
///
/// [`Error::Descriptors`] when the message has no descriptor,
/// [`Error::Unspecified`] or [`Error::EnumNumber`] for an enum value that
/// cannot be written, and [`Error::Timestamp`] or [`Error::Decode`] when a
/// value does not transcode.
pub fn to_value<M: Message + Name>(message: &M) -> Result<Json, Error> {
    let desc = json::descriptor::<M>().map_err(|reason| Error::Descriptors { reason })?;
    let mut dynamic =
        DynamicMessage::decode(desc, message.encode_to_vec().as_slice()).map_err(|error| {
            Error::Decode {
                reason: error.to_string(),
            }
        })?;
    json::redact(&mut dynamic).map_err(|error| Error::Decode {
        reason: error.to_string(),
    })?;
    write_message(&dynamic, "")
}

/// Writes `message` in serde naming, with every `Secret` redacted, as compact
/// JSON text: the value [`to_value`] gives, with every object's keys in the
/// declaration order of its message's fields at every depth, and a map's keys
/// in code-point order.
///
/// # Errors
///
/// As [`to_value`].
pub fn to_text<M: Message + Name>(message: &M) -> Result<String, Error> {
    let desc = json::descriptor::<M>().map_err(|reason| Error::Descriptors { reason })?;
    let mut dynamic =
        DynamicMessage::decode(desc, message.encode_to_vec().as_slice()).map_err(|error| {
            Error::Decode {
                reason: error.to_string(),
            }
        })?;
    json::redact(&mut dynamic).map_err(|error| Error::Decode {
        reason: error.to_string(),
    })?;
    let mut out = String::new();
    write_ordered(&write_message_ordered(&dynamic, "")?, &mut out);
    Ok(out)
}

/// Writes the value numbered `number` of the enum named `enum_full_name`, for
/// example `mintswarm.runner.v1.StepKind`, as its serde name.
///
/// # Errors
///
/// [`Error::Descriptors`] when there is no such enum, [`Error::Unspecified`]
/// for 0 and [`Error::EnumNumber`] for a number the enum lacks.
pub fn enum_to_value(enum_full_name: &str, number: i32) -> Result<Json, Error> {
    write_enum(&enum_descriptor(enum_full_name)?, number, "")
}

/// Reads a message of type `M` from its serde naming, with unknown keys
/// treated as `read` says.
///
/// # Errors
///
/// Any of [`Error`]'s classes but [`Error::EnumNumber`], each with the path
/// of the value refused.
pub fn from_value<M: Message + Name + Default>(value: &Json, read: Read) -> Result<M, Error> {
    let desc = json::descriptor::<M>().map_err(|reason| Error::Descriptors { reason })?;
    let dynamic = read_message(desc, value, "", read)?;
    if json::holds_secret(&dynamic) {
        return Err(Error::Secret {
            path: String::new(),
        });
    }
    dynamic.transcode_to::<M>().map_err(|error| Error::Decode {
        reason: error.to_string(),
    })
}

/// Reads the number of a value of the enum named `enum_full_name`, for
/// example `mintswarm.runner.v1.StepKind`, from its serde name.
///
/// # Errors
///
/// [`Error::Descriptors`] when there is no such enum, [`Error::Type`] for a
/// value that is not a string, [`Error::Unspecified`] for `unspecified` and
/// [`Error::Enum`] for a name the enum lacks.
pub fn enum_from_value(enum_full_name: &str, value: &Json) -> Result<i32, Error> {
    read_enum(&enum_descriptor(enum_full_name)?, value, "")
}

/// A written value whose objects keep their keys in the order written.
enum Ordered {
    /// A value with no object or array in it.
    Leaf(Json),
    /// An array.
    Array(Vec<Ordered>),
    /// An object, its keys in order.
    Object(Vec<(String, Ordered)>),
}

impl Ordered {
    /// The value as a [`Json`], whose objects sort their keys.
    fn into_json(self) -> Json {
        match self {
            Ordered::Leaf(value) => value,
            Ordered::Array(items) => {
                Json::Array(items.into_iter().map(Ordered::into_json).collect())
            }
            Ordered::Object(entries) => Json::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, value.into_json()))
                    .collect(),
            ),
        }
    }
}

/// Appends `value` to `out` as compact JSON text.
fn write_ordered(value: &Ordered, out: &mut String) {
    match value {
        Ordered::Leaf(value) => out.push_str(&value.to_string()),
        Ordered::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_ordered(item, out);
            }
            out.push(']');
        }
        Ordered::Object(entries) => {
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Json::String(key.clone()).to_string());
                out.push(':');
                write_ordered(item, out);
            }
            out.push('}');
        }
    }
}

/// Writes every field of `message`.
fn write_message(message: &DynamicMessage, path: &str) -> Result<Json, Error> {
    write_message_ordered(message, path).map(Ordered::into_json)
}

/// Writes every field of `message`, in declaration order.
fn write_message_ordered(message: &DynamicMessage, path: &str) -> Result<Ordered, Error> {
    let mut object = Vec::new();
    for field in message.descriptor().fields() {
        let at = key_path(path, field.name());
        let value = if field.is_map() {
            write_map(&field, &message.get_field(&field), &at)?
        } else if field.is_list() {
            write_list(&field, &message.get_field(&field), &at)?
        } else if field.supports_presence() && !message.has_field(&field) {
            Ordered::Leaf(Json::Null)
        } else {
            match (field.kind(), message.get_field(&field).as_ref()) {
                (Kind::Enum(_), Value::EnumNumber(0)) => Ordered::Leaf(Json::Null),
                (kind, value) => write_single(&kind, value, &at)?,
            }
        };
        object.push((field.name().to_owned(), value));
    }
    Ok(Ordered::Object(object))
}

/// Writes the repeated field `field`, holding `value`.
fn write_list(field: &FieldDescriptor, value: &Value, path: &str) -> Result<Ordered, Error> {
    let kind = field.kind();
    let items = value.as_list().unwrap_or_default();
    items
        .iter()
        .enumerate()
        .map(|(index, item)| write_single(&kind, item, &index_path(path, index)))
        .collect::<Result<Vec<_>, _>>()
        .map(Ordered::Array)
}

/// Writes the map field `field`, holding `value`, its keys in code-point
/// order.
fn write_map(field: &FieldDescriptor, value: &Value, path: &str) -> Result<Ordered, Error> {
    let kind = map_value_kind(field)?;
    let mut object = Vec::new();
    for (key, item) in value.as_map().into_iter().flatten() {
        let key = match key {
            MapKey::Bool(b) => b.to_string(),
            MapKey::I32(n) => n.to_string(),
            MapKey::I64(n) => n.to_string(),
            MapKey::U32(n) => n.to_string(),
            MapKey::U64(n) => n.to_string(),
            MapKey::String(s) => s.clone(),
        };
        let written = write_single(&kind, item, &key_path(path, &key))?;
        object.push((key, written));
    }
    object.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(Ordered::Object(object))
}

/// The kind of the values of the map field `field`.
fn map_value_kind(field: &FieldDescriptor) -> Result<Kind, Error> {
    match field.kind() {
        Kind::Message(entry) => Ok(entry.map_entry_value_field().kind()),
        _ => Err(Error::Descriptors {
            reason: format!("{} is a map without an entry message", field.full_name()),
        }),
    }
}

/// The kind of the keys of the map field `field`.
fn map_key_kind(field: &FieldDescriptor) -> Result<Kind, Error> {
    match field.kind() {
        Kind::Message(entry) => Ok(entry.map_entry_key_field().kind()),
        _ => Err(Error::Descriptors {
            reason: format!("{} is a map without an entry message", field.full_name()),
        }),
    }
}

/// Writes one value of kind `kind`; an enum's 0 is refused here, since a
/// singular field writes it as `null` before calling this.
fn write_single(kind: &Kind, value: &Value, path: &str) -> Result<Ordered, Error> {
    Ok(Ordered::Leaf(match value {
        Value::Bool(b) => Json::Bool(*b),
        Value::I32(n) => Json::from(*n),
        Value::I64(n) => Json::from(*n),
        Value::U32(n) => Json::from(*n),
        Value::U64(n) => Json::from(*n),
        Value::F32(x) => Json::from(*x),
        Value::F64(x) => Json::from(*x),
        Value::String(s) => Json::String(s.clone()),
        Value::Bytes(bytes) => Json::Array(bytes.iter().map(|b| Json::from(*b)).collect()),
        Value::EnumNumber(number) => match kind {
            Kind::Enum(desc) => write_enum(desc, *number, path)?,
            _ => {
                return Err(Error::Descriptors {
                    reason: format!("{path} holds an enum number but is no enum"),
                });
            }
        },
        Value::Message(message) if message.descriptor().full_name() == TIMESTAMP => {
            let timestamp: Timestamp = message.transcode_to().map_err(|_| Error::Timestamp {
                path: path.to_owned(),
            })?;
            Json::String(timestamp.to_string())
        }
        Value::Message(message) => return write_message_ordered(message, path),
        Value::List(_) | Value::Map(_) => {
            return Err(Error::Descriptors {
                reason: format!("{path} nests a list or map in a list or map"),
            });
        }
    }))
}

/// Writes the value numbered `number` of `desc`.
fn write_enum(desc: &EnumDescriptor, number: i32, path: &str) -> Result<Json, Error> {
    if number == 0 {
        return Err(Error::Unspecified {
            path: path.to_owned(),
        });
    }
    let value = desc.get_value(number).ok_or_else(|| Error::EnumNumber {
        path: path.to_owned(),
        number,
    })?;
    serde_name(&value)
        .map(Json::String)
        .map_err(|error| Error::Descriptors {
            reason: error.to_string(),
        })
}

/// Reads a message of `desc` from `value`.
fn read_message(
    desc: MessageDescriptor,
    value: &Json,
    path: &str,
    read: Read,
) -> Result<DynamicMessage, Error> {
    let object = value.as_object().ok_or_else(|| Error::Type {
        path: path.to_owned(),
        expected: "an object",
    })?;
    for oneof in desc.oneofs().filter(|oneof| !oneof.is_synthetic()) {
        let set = oneof
            .fields()
            .filter(|field| object.get(field.name()).is_some_and(|v| !v.is_null()))
            .count();
        if set > 1 {
            return Err(Error::Oneof {
                path: path.to_owned(),
                oneof: oneof.name().to_owned(),
            });
        }
    }
    let mut message = DynamicMessage::new(desc.clone());
    for (key, item) in object {
        let at = key_path(path, key);
        let Some(field) = desc.get_field_by_name(key) else {
            match read {
                Read::Strict => return Err(Error::UnknownKey { path: at }),
                Read::Lenient => continue,
            }
        };
        if item.is_null() {
            continue;
        }
        let read_value = if field.is_map() {
            read_map(&field, item, &at, read)?
        } else if field.is_list() {
            read_list(&field, item, &at, read)?
        } else {
            read_single(&field.kind(), item, &at, read)?
        };
        message.set_field(&field, read_value);
    }
    Ok(message)
}

/// Reads the repeated field `field` from `value`.
fn read_list(
    field: &FieldDescriptor,
    value: &Json,
    path: &str,
    read: Read,
) -> Result<Value, Error> {
    let items = value.as_array().ok_or_else(|| Error::Type {
        path: path.to_owned(),
        expected: "an array",
    })?;
    let kind = field.kind();
    items
        .iter()
        .enumerate()
        .map(|(index, item)| read_single(&kind, item, &index_path(path, index), read))
        .collect::<Result<Vec<_>, _>>()
        .map(Value::List)
}

/// Reads the map field `field` from `value`.
fn read_map(field: &FieldDescriptor, value: &Json, path: &str, read: Read) -> Result<Value, Error> {
    let object = value.as_object().ok_or_else(|| Error::Type {
        path: path.to_owned(),
        expected: "an object",
    })?;
    let key_kind = map_key_kind(field)?;
    let value_kind = map_value_kind(field)?;
    let mut map = HashMap::new();
    for (key, item) in object {
        let at = key_path(path, key);
        let parsed = read_key(&key_kind, key, &at)?;
        map.insert(parsed, read_single(&value_kind, item, &at, read)?);
    }
    Ok(Value::Map(map))
}

/// Reads a map key of kind `kind` from its string form.
fn read_key(kind: &Kind, key: &str, path: &str) -> Result<MapKey, Error> {
    let range = || Error::Range {
        path: path.to_owned(),
    };
    let integer = || Error::Type {
        path: path.to_owned(),
        expected: "an integer key",
    };
    Ok(match kind {
        Kind::String => MapKey::String(key.to_owned()),
        Kind::Bool => match key {
            "true" => MapKey::Bool(true),
            "false" => MapKey::Bool(false),
            _ => {
                return Err(Error::Type {
                    path: path.to_owned(),
                    expected: "true or false",
                });
            }
        },
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => {
            MapKey::I32(i32::try_from(parse_key(key).ok_or_else(integer)?).map_err(|_| range())?)
        }
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => {
            MapKey::I64(i64::try_from(parse_key(key).ok_or_else(integer)?).map_err(|_| range())?)
        }
        Kind::Uint32 | Kind::Fixed32 => {
            MapKey::U32(u32::try_from(parse_key(key).ok_or_else(integer)?).map_err(|_| range())?)
        }
        Kind::Uint64 | Kind::Fixed64 => {
            MapKey::U64(u64::try_from(parse_key(key).ok_or_else(integer)?).map_err(|_| range())?)
        }
        _ => {
            return Err(Error::Descriptors {
                reason: format!("{path} is a map key of a kind no map takes"),
            });
        }
    })
}

/// An integer map key, widened.
fn parse_key(key: &str) -> Option<i128> {
    key.parse().ok()
}

/// An integer JSON value, widened.
fn integer(value: &Json, path: &str) -> Result<i128, Error> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
        .ok_or_else(|| Error::Type {
            path: path.to_owned(),
            expected: "an integer",
        })
}

/// Reads one value of kind `kind` from `value`, which is not `null` unless
/// it is refused.
fn read_single(kind: &Kind, value: &Json, path: &str, read: Read) -> Result<Value, Error> {
    let range = || Error::Range {
        path: path.to_owned(),
    };
    let expected = |expected| Error::Type {
        path: path.to_owned(),
        expected,
    };
    Ok(match kind {
        Kind::Double => Value::F64(value.as_f64().ok_or_else(|| expected("a number"))?),
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a float field holds the nearest f32, as serde reads one"
        )]
        Kind::Float => Value::F32(value.as_f64().ok_or_else(|| expected("a number"))? as f32),
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => {
            Value::I32(i32::try_from(integer(value, path)?).map_err(|_| range())?)
        }
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => {
            Value::I64(i64::try_from(integer(value, path)?).map_err(|_| range())?)
        }
        Kind::Uint32 | Kind::Fixed32 => {
            Value::U32(u32::try_from(integer(value, path)?).map_err(|_| range())?)
        }
        Kind::Uint64 | Kind::Fixed64 => {
            Value::U64(u64::try_from(integer(value, path)?).map_err(|_| range())?)
        }
        Kind::Bool => Value::Bool(value.as_bool().ok_or_else(|| expected("true or false"))?),
        Kind::String => Value::String(
            value
                .as_str()
                .ok_or_else(|| expected("a string"))?
                .to_owned(),
        ),
        Kind::Bytes => {
            let items = value
                .as_array()
                .ok_or_else(|| expected("an array of bytes"))?;
            let bytes = items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let at = index_path(path, index);
                    u8::try_from(integer(item, &at)?).map_err(|_| Error::Range { path: at })
                })
                .collect::<Result<Vec<u8>, _>>()?;
            Value::Bytes(Bytes::from(bytes))
        }
        Kind::Enum(desc) => Value::EnumNumber(read_enum(desc, value, path)?),
        Kind::Message(desc) if desc.full_name() == TIMESTAMP => {
            let text = value
                .as_str()
                .ok_or_else(|| expected("an RFC 3339 string"))?;
            let timestamp = Timestamp::from_str(text).map_err(|_| Error::Timestamp {
                path: path.to_owned(),
            })?;
            let mut message = DynamicMessage::new(desc.clone());
            message
                .transcode_from(&timestamp)
                .map_err(|error| Error::Decode {
                    reason: error.to_string(),
                })?;
            Value::Message(message)
        }
        Kind::Message(desc) => Value::Message(read_message(desc.clone(), value, path, read)?),
    })
}

/// Reads the number of a value of `desc` from its serde name.
fn read_enum(desc: &EnumDescriptor, value: &Json, path: &str) -> Result<i32, Error> {
    let name = value.as_str().ok_or_else(|| Error::Type {
        path: path.to_owned(),
        expected: "an enum name",
    })?;
    for candidate in desc.values() {
        let candidate_name = serde_name(&candidate).map_err(|error| Error::Descriptors {
            reason: error.to_string(),
        })?;
        if candidate_name == name {
            if candidate.number() == 0 {
                return Err(Error::Unspecified {
                    path: path.to_owned(),
                });
            }
            return Ok(candidate.number());
        }
    }
    Err(Error::Enum {
        path: path.to_owned(),
        name: name.to_owned(),
    })
}
