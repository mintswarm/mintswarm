//! The frontmatter of a stage artefact: the YAML block that opens the document, holding the
//! header and the kind's data keys at its top level.
//!
//! The header is the proto `StageResult` without the two fields the saver fills, `outputs` and
//! `round`: [`Header`]. A kind's data keys are the fields of the message its `artefact_data`
//! option names, [`ArtefactKind::data_message`]; a kind without that option has the header keys
//! only, read here with [`NoData`]. A kind whose [`ArtefactKind::has_frontmatter`] is false has
//! no frontmatter. `mintswarm-server check --frontmatter-schemas` keeps one generated JSON Schema
//! per kind under `api/schemas/runner/v1/frontmatter/`, and [`Frontmatter::from_value`] reads a
//! kind's frontmatter by the same rules: snake_case keys, lower-case enum values, no other key,
//! no line break in any string, and the kind's own `artefact`.
//!
//! The keys are split between the header and the data by the field names serde derive gives the
//! two types themselves, so no list of keys is written here.

use std::fmt;

use serde::de::{self, DeserializeOwned, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::artefact::ArtefactKind;
use crate::question::{Question, null_as_default};
use crate::work::OutcomeStatus;

/// The frontmatter header: the proto `StageResult`'s fields but `outputs` and `round`, with the
/// serde names `StageOutcome` uses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub status: OutcomeStatus,
    /// The kind of the artefact; the kind the frontmatter is read for.
    pub artefact: ArtefactKind,
    /// The stage's open questions and assumptions.
    #[serde(default, deserialize_with = "null_as_default")]
    pub questions: Vec<Question>,
    /// Non-empty for `failed`.
    pub reason: String,
    /// The commit message implement and address propose.
    #[serde(default)]
    pub commit: Option<String>,
    /// The PR title the first implement round proposes.
    #[serde(default)]
    pub pr_title: Option<String>,
}

impl Header {
    /// The header's keys, as serde derive names its fields.
    pub fn field_names() -> &'static [&'static str] {
        // `Header` derives `Deserialize` for a plain struct, so its names are always captured.
        struct_fields::<Self>().unwrap_or_default()
    }
}

/// The data of a kind without data keys: no field, and any key refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoData {}

/// A kind's frontmatter: the header and the kind's data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontmatter<D = NoData> {
    pub header: Header,
    pub data: D,
}

/// Why a frontmatter was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrontmatterError {
    /// The kind's documents carry no frontmatter.
    NoFrontmatter { kind: ArtefactKind },
    /// The frontmatter is not a mapping.
    NotMapping,
    /// A string holds a carriage return or a line feed; `at` is its path, such as
    /// `$.questions[0].why`.
    LineBreak { at: String },
    /// The data type does not name its fields through serde derive, for example because it
    /// flattens or has a hand-written `Deserialize`.
    DataNotAStruct,
    /// A data field is named like a header field.
    DataClash { key: String },
    /// A key is neither a header key nor a data key.
    UnknownKey { key: String },
    /// The header keys do not read as a [`Header`], for example because `artefact` is missing.
    Header(String),
    /// The data keys do not read as the data type.
    Data(String),
    /// The `artefact` is another kind than the one read for.
    WrongKind {
        expected: ArtefactKind,
        found: ArtefactKind,
    },
}

impl fmt::Display for FrontmatterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFrontmatter { kind } => {
                write!(f, "a {} document carries no frontmatter", kind.as_str())
            }
            Self::NotMapping => f.write_str("the frontmatter is not a mapping"),
            Self::LineBreak { at } => write!(f, "{at} holds a line break"),
            Self::DataNotAStruct => f.write_str("the data type names no fields"),
            Self::DataClash { key } => write!(f, "the data key {key} is a header key"),
            Self::UnknownKey { key } => write!(f, "unknown key {key}"),
            Self::Header(detail) => write!(f, "the header does not read: {detail}"),
            Self::Data(detail) => write!(f, "the data does not read: {detail}"),
            Self::WrongKind { expected, found } => write!(
                f,
                "the artefact is {}, not {}",
                found.as_str(),
                expected.as_str()
            ),
        }
    }
}

impl std::error::Error for FrontmatterError {}

impl<D: DeserializeOwned> Frontmatter<D> {
    /// Reads `value` as the frontmatter of a `kind` document.
    ///
    /// # Errors
    ///
    /// In this order: [`FrontmatterError::NoFrontmatter`] for a kind without frontmatter,
    /// [`FrontmatterError::NotMapping`], [`FrontmatterError::LineBreak`] for the first string
    /// with a line break, [`FrontmatterError::DataNotAStruct`] and
    /// [`FrontmatterError::DataClash`] for a data type that cannot split the keys,
    /// [`FrontmatterError::UnknownKey`] for the first key in neither type,
    /// [`FrontmatterError::Header`] and [`FrontmatterError::Data`] when either part does not
    /// deserialise, and [`FrontmatterError::WrongKind`].
    pub fn from_value(kind: ArtefactKind, value: Value) -> Result<Self, FrontmatterError> {
        if !kind.has_frontmatter() {
            return Err(FrontmatterError::NoFrontmatter { kind });
        }
        let Value::Object(object) = value else {
            return Err(FrontmatterError::NotMapping);
        };
        for (key, field) in &object {
            line_break(field, &format!("$.{key}"))?;
        }
        let header_names = Header::field_names();
        let data_names = struct_fields::<D>().ok_or(FrontmatterError::DataNotAStruct)?;
        if let Some(key) = data_names.iter().find(|name| header_names.contains(name)) {
            return Err(FrontmatterError::DataClash {
                key: (*key).to_owned(),
            });
        }

        let mut header = Map::new();
        let mut data = Map::new();
        for (key, field) in object {
            if header_names.contains(&key.as_str()) {
                header.insert(key, field);
            } else if data_names.contains(&key.as_str()) {
                data.insert(key, field);
            } else {
                return Err(FrontmatterError::UnknownKey { key });
            }
        }
        let header: Header = serde_json::from_value(Value::Object(header))
            .map_err(|error| FrontmatterError::Header(error.to_string()))?;
        let data: D = serde_json::from_value(Value::Object(data))
            .map_err(|error| FrontmatterError::Data(error.to_string()))?;
        if header.artefact != kind {
            return Err(FrontmatterError::WrongKind {
                expected: kind,
                found: header.artefact,
            });
        }
        Ok(Self { header, data })
    }
}

/// Refuses the first string in `value`, at path `at`, that holds `\r` or `\n`.
fn line_break(value: &Value, at: &str) -> Result<(), FrontmatterError> {
    match value {
        Value::String(text) if text.contains(['\r', '\n']) => {
            Err(FrontmatterError::LineBreak { at: at.to_owned() })
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(index, item)| line_break(item, &format!("{at}[{index}]"))),
        Value::Object(object) => object
            .iter()
            .try_for_each(|(key, field)| line_break(field, &format!("{at}.{key}"))),
        _ => Ok(()),
    }
}

/// The field names serde derive passes to `deserialize_struct` for `T`, or `None` when `T` does
/// not deserialise as a plain struct.
fn struct_fields<T: DeserializeOwned>() -> Option<&'static [&'static str]> {
    let mut fields = None;
    // The capturing deserialiser always fails once it has the names; the error is not needed.
    let _ = T::deserialize(Capture {
        fields: &mut fields,
    });
    fields
}

/// A deserialiser that records the field names of a `deserialize_struct` call and fails every
/// call.
struct Capture<'a> {
    fields: &'a mut Option<&'static [&'static str]>,
}

impl<'de> de::Deserializer<'de> for Capture<'_> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::custom("only the field names are read"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        *self.fields = Some(fields);
        Err(de::Error::custom("only the field names are read"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier
        ignored_any
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::{Value, json};

    use super::{Frontmatter, FrontmatterError, Header, NoData, struct_fields};
    use crate::artefact::ArtefactKind;
    use crate::work::OutcomeStatus;

    fn minimal() -> Value {
        json!({
            "status": "complete",
            "artefact": "plan",
            "reason": "",
            "pr_title": "feat(domain): a title",
            "commit": null,
        })
    }

    fn read(value: Value) -> Result<Frontmatter, FrontmatterError> {
        Frontmatter::<NoData>::from_value(ArtefactKind::Plan, value)
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SomeData {
        size: String,
        #[serde(default)]
        extra: Vec<String>,
    }

    #[derive(Debug, Deserialize)]
    struct Clashing {
        #[serde(rename = "reason")]
        _reason: String,
    }

    #[derive(Debug, Deserialize)]
    struct Flattened {
        #[serde(flatten)]
        _inner: SomeData,
    }

    #[test]
    fn the_minimal_frontmatter_reads() {
        let frontmatter = read(minimal()).expect("the minimal frontmatter reads");
        assert_eq!(frontmatter.header.status, OutcomeStatus::Complete);
        assert_eq!(frontmatter.header.artefact, ArtefactKind::Plan);
        assert!(frontmatter.header.questions.is_empty());
        assert_eq!(frontmatter.header.commit, None);
        assert_eq!(
            frontmatter.header.pr_title.as_deref(),
            Some("feat(domain): a title")
        );
    }

    #[test]
    fn null_questions_read_as_none() {
        let mut value = minimal();
        value["questions"] = Value::Null;
        assert!(
            read(value)
                .expect("null questions read")
                .header
                .questions
                .is_empty()
        );
    }

    #[test]
    fn the_header_names_are_its_fields() {
        assert_eq!(
            Header::field_names(),
            [
                "status",
                "artefact",
                "questions",
                "reason",
                "commit",
                "pr_title"
            ]
        );
    }

    #[test]
    fn a_kind_without_frontmatter_is_refused() {
        let mut value = minimal();
        value["artefact"] = json!("decision");
        assert_eq!(
            Frontmatter::<NoData>::from_value(ArtefactKind::Decision, value),
            Err(FrontmatterError::NoFrontmatter {
                kind: ArtefactKind::Decision
            })
        );
    }

    #[test]
    fn a_non_mapping_is_refused() {
        assert_eq!(read(json!(["status"])), Err(FrontmatterError::NotMapping));
    }

    #[test]
    fn a_line_break_is_refused_at_any_depth() {
        let mut value = minimal();
        value["reason"] = json!("one\ntwo");
        assert!(matches!(read(value), Err(FrontmatterError::LineBreak { at }) if at == "$.reason"));

        let mut value = minimal();
        value["questions"] = json!([{ "why": "one\rtwo" }]);
        assert!(matches!(
            read(value),
            Err(FrontmatterError::LineBreak { at }) if at == "$.questions[0].why"
        ));
    }

    #[test]
    fn an_unknown_key_is_refused() {
        let mut value = minimal();
        value["prTitle"] = json!("x");
        assert!(
            matches!(read(value), Err(FrontmatterError::UnknownKey { key }) if key == "prTitle")
        );
    }

    #[test]
    fn a_header_that_does_not_read_is_refused() {
        let mut value = minimal();
        value.as_object_mut().expect("an object").remove("artefact");
        assert!(matches!(read(value), Err(FrontmatterError::Header(_))));

        let mut value = minimal();
        value["status"] = json!("COMPLETE");
        assert!(matches!(read(value), Err(FrontmatterError::Header(_))));
    }

    #[test]
    fn another_kind_is_refused() {
        let mut value = minimal();
        value["artefact"] = json!("analysis");
        assert_eq!(
            read(value),
            Err(FrontmatterError::WrongKind {
                expected: ArtefactKind::Plan,
                found: ArtefactKind::Analysis
            })
        );
    }

    #[test]
    fn data_keys_go_to_the_data() {
        let mut value = minimal();
        value["size"] = json!("L");
        let frontmatter =
            Frontmatter::<SomeData>::from_value(ArtefactKind::Plan, value).expect("the data reads");
        assert_eq!(frontmatter.data.size, "L");
        assert!(frontmatter.data.extra.is_empty());
        assert!(
            read({
                let mut value = minimal();
                value["size"] = json!("L");
                value
            })
            .is_err_and(|error| matches!(error, FrontmatterError::UnknownKey { .. }))
        );
    }

    #[test]
    fn data_that_does_not_read_is_refused() {
        assert!(matches!(
            Frontmatter::<SomeData>::from_value(ArtefactKind::Plan, minimal()),
            Err(FrontmatterError::Data(_))
        ));
    }

    #[test]
    fn a_data_type_that_cannot_split_the_keys_is_refused() {
        assert!(matches!(
            Frontmatter::<Clashing>::from_value(ArtefactKind::Plan, minimal()),
            Err(FrontmatterError::DataClash { key }) if key == "reason"
        ));
        assert!(matches!(
            Frontmatter::<Flattened>::from_value(ArtefactKind::Plan, minimal()),
            Err(FrontmatterError::DataNotAStruct)
        ));
    }

    #[test]
    fn no_data_names_no_fields() {
        assert_eq!(struct_fields::<NoData>(), Some(&[][..]));
        assert_eq!(struct_fields::<String>(), None);
    }
}
