//! The reader of a data-only kind's document: its data message alone, with no stage-result
//! header. [`read_data`] reads it for a kind the caller supplies, since the document names none,
//! into [`DataFrontmatter`], one variant per data-only kind.
//!
//! It applies the data message's generated rule table, [`crate::artefact::message_rules`], as
//! [`read_kind`](super::read_kind) applies it to a kind's data keys, and refuses any key that is
//! not a field of the variant's type, as serde derive names them.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::{FrontmatterError, check_object, struct_fields};
use crate::action_result::ResultData;
use crate::artefact::ArtefactKind;

/// A data-only kind's document, read as the type its data needs: one variant per data-only kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataFrontmatter {
    /// A `result`: the status, outcome and artefacts an action returns.
    Result(ResultData),
}

impl DataFrontmatter {
    /// The kind the document was read for.
    pub const fn kind(&self) -> ArtefactKind {
        match self {
            Self::Result(_) => ArtefactKind::Result,
        }
    }
}

/// Reads `value` as the document of the data-only `kind`.
///
/// # Errors
///
/// In this order: [`FrontmatterError::NotDataOnly`] for a kind that is not data-only,
/// [`FrontmatterError::NoDataReader`] for a data-only kind no arm here reads, whatever the value,
/// [`FrontmatterError::NotMapping`], then the first breach of the string and null rules of the
/// kind's data message, as [`Frontmatter::from_value`](super::Frontmatter::from_value) checks
/// them, [`FrontmatterError::UnknownKey`] for the first key that is no field of the data type,
/// and [`FrontmatterError::Data`] when the data does not deserialise.
pub fn read_data(kind: ArtefactKind, value: Value) -> Result<DataFrontmatter, FrontmatterError> {
    /// Reads a checked object as one data-only kind's variant.
    type Reader = fn(Map<String, Value>) -> Result<DataFrontmatter, FrontmatterError>;
    if !kind.is_data_only() {
        return Err(FrontmatterError::NotDataOnly { kind });
    }
    let reader: Reader = match kind {
        // Each data-only kind adds an arm here, beside a `DataFrontmatter` variant holding its
        // data type.
        ArtefactKind::Result => |object| read_object(object).map(DataFrontmatter::Result),
        _ => return Err(FrontmatterError::NoDataReader { kind }),
    };
    let Value::Object(object) = value else {
        return Err(FrontmatterError::NotMapping);
    };
    check_object(
        &object,
        kind.data_message().and_then(crate::artefact::message_rules),
        "$",
    )?;
    reader(object)
}

/// Reads `object` as `D`, refusing first a key that is no field of `D`.
fn read_object<D: DeserializeOwned>(object: Map<String, Value>) -> Result<D, FrontmatterError> {
    let names = struct_fields::<D>().ok_or(FrontmatterError::DataNotAStruct)?;
    if let Some(key) = object.keys().find(|key| !names.contains(&key.as_str())) {
        return Err(FrontmatterError::UnknownKey { key: key.clone() });
    }
    serde_json::from_value(Value::Object(object))
        .map_err(|error| FrontmatterError::Data(error.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{DataFrontmatter, read_data};
    use crate::action_result::{ResultArtefact, ResultData, ResultStatus};
    use crate::artefact::ArtefactKind;
    use crate::frontmatter::FrontmatterError;

    fn result(value: Value) -> Result<DataFrontmatter, FrontmatterError> {
        read_data(ArtefactKind::Result, value)
    }

    #[test]
    fn a_complete_result_with_an_outcome_reads() {
        let read = result(json!({
            "status": "complete",
            "outcome": "change",
            "artefacts": [{ "kind": "plan", "name": "plan" }],
        }))
        .expect("a complete result reads");
        assert_eq!(read.kind(), ArtefactKind::Result);
        assert_eq!(
            read,
            DataFrontmatter::Result(ResultData {
                status: ResultStatus::Complete,
                outcome: Some("change".to_owned()),
                artefacts: vec![ResultArtefact {
                    kind: "plan".to_owned(),
                    name: "plan".to_owned(),
                }],
            })
        );
    }

    #[test]
    fn a_suspended_result_without_an_outcome_reads() {
        let read = result(json!({ "status": "suspended" })).expect("a suspended result reads");
        assert_eq!(
            read,
            DataFrontmatter::Result(ResultData {
                status: ResultStatus::Suspended,
                outcome: None,
                artefacts: Vec::new(),
            })
        );
    }

    #[test]
    fn an_unknown_status_is_refused() {
        assert!(matches!(
            result(json!({ "status": "done" })),
            Err(FrontmatterError::Data(_))
        ));
    }

    #[test]
    fn a_result_breaking_its_rules_or_keys_is_refused() {
        assert!(matches!(
            result(json!({ "status": "complete", "outcome": "two\nlines" })),
            Err(FrontmatterError::LineBreak { at }) if at == "$.outcome"
        ));
        assert!(matches!(
            result(json!({ "status": "complete", "outcome": "" })),
            Err(FrontmatterError::Empty { at }) if at == "$.outcome"
        ));
        assert!(matches!(
            result(json!({ "status": "failed", "artefacts": null })),
            Err(FrontmatterError::Null { at }) if at == "$.artefacts"
        ));
        assert!(matches!(
            result(json!({ "status": "failed", "artefact": "result" })),
            Err(FrontmatterError::UnknownKey { key }) if key == "artefact"
        ));
        assert!(matches!(
            result(
                json!({ "status": "failed", "artefacts": [{ "kind": "plan", "name": "p", "x": 1 }] })
            ),
            Err(FrontmatterError::Data(_))
        ));
        assert!(matches!(
            result(json!([])),
            Err(FrontmatterError::NotMapping)
        ));
    }

    #[test]
    fn a_kind_that_is_not_data_only_is_refused() {
        for kind in ArtefactKind::ALL
            .into_iter()
            .filter(|kind| !kind.is_data_only())
        {
            assert_eq!(
                read_data(kind, json!({})),
                Err(FrontmatterError::NotDataOnly { kind }),
                "{kind:?}"
            );
        }
    }
}
