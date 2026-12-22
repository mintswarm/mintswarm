//! The JSON form of a probe's result, which a `script` probe prints and the store keeps: the plain
//! string `"unknown"`, or `{"known": {"version": …, "facts": {…}}}`.
//!
//! - **Writing.** A result with none is `unknown`. `version` is left out only when it is `None`,
//!   so an empty version is written as `""`. A fact with no value is left out, and so is `facts`
//!   when no fact has a value. The keys are written in that order, `version` and then `facts`,
//!   and the facts sorted by name.
//! - **Reading.** serde's externally tagged form of an enum: `"unknown"` or `{"unknown": null}`,
//!   and `{"known": …}` with a map or an array of `version` and then `facts`, each defaulted when
//!   missing. An unknown, duplicate or extra field is refused, and so is any other variant. A
//!   `null` version is `None`; `facts` is a map. A fact is a boolean, an integer that fits an
//!   `i64` or a string; a float, `null`, a list or a map is refused. A fact named twice keeps its
//!   last value.

use std::collections::BTreeMap;
use std::fmt;

use mintswarm_proto::runner::v1::probe_result::{self, fact};
use serde::de::{self, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde::ser::{SerializeMap, SerializeStructVariant, Serializer};
use serde::{Deserialize, Serialize};

/// The enum's name, as serde's protocol passes it.
const NAME: &str = "ProbeResult";

/// The variants, in their order.
const VARIANTS: &[&str] = &["unknown", "known"];

/// The fields of `known`, in their order.
const FIELDS: &[&str] = &["version", "facts"];

/// `result` in the JSON form; `None` is `unknown`.
pub(super) fn write(result: Option<&probe_result::Result>) -> String {
    // The form always serialises: its keys are strings and its values plain.
    serde_json::to_string(&Written(result)).unwrap_or_default()
}

/// The result `text` holds in the JSON form.
pub(super) fn read(text: &str) -> Result<probe_result::Result, serde_json::Error> {
    serde_json::from_str::<Read>(text).map(|read| read.0)
}

/// A result to write.
struct Written<'r>(Option<&'r probe_result::Result>);

impl Serialize for Written<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Some(probe_result::Result::Known(known)) = self.0 else {
            return serializer.serialize_unit_variant(NAME, 0, VARIANTS[0]);
        };
        let has_facts = known.facts.values().any(|fact| fact.value.is_some());
        let len = usize::from(known.version.is_some()) + usize::from(has_facts);
        let mut variant = serializer.serialize_struct_variant(NAME, 1, VARIANTS[1], len)?;
        match &known.version {
            Some(version) => variant.serialize_field(FIELDS[0], version)?,
            None => variant.skip_field(FIELDS[0])?,
        }
        if has_facts {
            variant.serialize_field(FIELDS[1], &WrittenFacts(&known.facts))?;
        } else {
            variant.skip_field(FIELDS[1])?;
        }
        variant.end()
    }
}

/// The facts to write, those with a value only.
struct WrittenFacts<'f>(&'f BTreeMap<String, probe_result::Fact>);

impl Serialize for WrittenFacts<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let facts: Vec<(&String, &fact::Value)> = self
            .0
            .iter()
            .filter_map(|(name, fact)| Some((name, fact.value.as_ref()?)))
            .collect();
        let mut map = serializer.serialize_map(Some(facts.len()))?;
        for (name, value) in facts {
            match value {
                fact::Value::Flag(flag) => map.serialize_entry(name, flag)?,
                fact::Value::Integer(integer) => map.serialize_entry(name, integer)?,
                fact::Value::Text(text) => map.serialize_entry(name, text)?,
            }
        }
        map.end()
    }
}

/// A result read.
struct Read(probe_result::Result);

impl<'de> Deserialize<'de> for Read {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_enum(NAME, VARIANTS, ResultVisitor)
            .map(Read)
    }
}

/// A variant's name.
enum Variant {
    Unknown,
    Known,
}

impl<'de> Deserialize<'de> for Variant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Names;
        impl Visitor<'_> for Names {
            type Value = Variant;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("variant identifier")
            }

            fn visit_str<E: de::Error>(self, name: &str) -> Result<Variant, E> {
                match name {
                    "unknown" => Ok(Variant::Unknown),
                    "known" => Ok(Variant::Known),
                    _ => Err(E::unknown_variant(name, VARIANTS)),
                }
            }
        }
        deserializer.deserialize_identifier(Names)
    }
}

/// A field of `known`.
enum Field {
    Version,
    Facts,
}

impl<'de> Deserialize<'de> for Field {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Names;
        impl Visitor<'_> for Names {
            type Value = Field;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("field identifier")
            }

            fn visit_str<E: de::Error>(self, name: &str) -> Result<Field, E> {
                match name {
                    "version" => Ok(Field::Version),
                    "facts" => Ok(Field::Facts),
                    _ => Err(E::unknown_field(name, FIELDS)),
                }
            }
        }
        deserializer.deserialize_identifier(Names)
    }
}

/// Reads the enum.
struct ResultVisitor;

impl<'de> Visitor<'de> for ResultVisitor {
    type Value = probe_result::Result;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("enum ProbeResult")
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        match data.variant()? {
            (Variant::Unknown, access) => {
                access.unit_variant()?;
                Ok(probe_result::Result::Unknown(probe_result::Unknown {}))
            }
            (Variant::Known, access) => access.struct_variant(FIELDS, KnownVisitor),
        }
    }
}

/// Reads the `known` variant, as a map or an array.
struct KnownVisitor;

impl<'de> Visitor<'de> for KnownVisitor {
    type Value = probe_result::Result;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("struct variant ProbeResult::Known")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let version = seq.next_element::<Option<String>>()?.unwrap_or_default();
        let facts = seq.next_element::<Facts>()?.unwrap_or_default();
        Ok(known(version, facts))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut version: Option<Option<String>> = None;
        let mut facts: Option<Facts> = None;
        while let Some(field) = map.next_key::<Field>()? {
            match field {
                Field::Version => {
                    if version.is_some() {
                        return Err(de::Error::duplicate_field(FIELDS[0]));
                    }
                    version = Some(map.next_value()?);
                }
                Field::Facts => {
                    if facts.is_some() {
                        return Err(de::Error::duplicate_field(FIELDS[1]));
                    }
                    facts = Some(map.next_value()?);
                }
            }
        }
        Ok(known(
            version.unwrap_or_default(),
            facts.unwrap_or_default(),
        ))
    }
}

/// The `known` result of `version` and `facts`.
fn known(version: Option<String>, facts: Facts) -> probe_result::Result {
    probe_result::Result::Known(probe_result::Known {
        version,
        facts: facts.0,
    })
}

/// The facts read, by name.
#[derive(Default)]
struct Facts(BTreeMap<String, probe_result::Fact>);

impl<'de> Deserialize<'de> for Facts {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Facts;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Facts, A::Error> {
                let mut facts = BTreeMap::new();
                while let Some((name, Value(value))) = map.next_entry::<String, Value>()? {
                    facts.insert(name, probe_result::Fact { value: Some(value) });
                }
                Ok(Facts(facts))
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

/// A fact's value read.
struct Value(fact::Value);

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Plain;
        impl Visitor<'_> for Plain {
            type Value = Value;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a boolean, an integer or a string")
            }

            fn visit_bool<E: de::Error>(self, flag: bool) -> Result<Value, E> {
                Ok(Value(fact::Value::Flag(flag)))
            }

            fn visit_i64<E: de::Error>(self, integer: i64) -> Result<Value, E> {
                Ok(Value(fact::Value::Integer(integer)))
            }

            fn visit_u64<E: de::Error>(self, integer: u64) -> Result<Value, E> {
                i64::try_from(integer)
                    .map(|integer| Value(fact::Value::Integer(integer)))
                    .map_err(|_| E::invalid_value(de::Unexpected::Unsigned(integer), &self))
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Value, E> {
                Ok(Value(fact::Value::Text(text.to_owned())))
            }

            fn visit_string<E: de::Error>(self, text: String) -> Result<Value, E> {
                Ok(Value(fact::Value::Text(text)))
            }
        }
        deserializer.deserialize_any(Plain)
    }
}
