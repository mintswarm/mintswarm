//! The JSON Schema 2020-12 check of a custom kind's frontmatter: [`PinnedSchema`] compiles a
//! `frontmatter.schema` file once and validates frontmatter values against it. The loader
//! compiles every kind schema with it in phase 2, and the runner checks an output's frontmatter
//! with the same type, so the two never disagree about what a valid schema is.
//!
//! [`PinnedSchema::compile`] runs four checks in order, and builds the validator only when all
//! pass:
//!
//! 1. the bytes parse as JSON;
//! 2. the root `$schema`, when given, is [`DIALECT`], with or without a trailing `#`; an absent
//!    one reads as 2020-12;
//! 3. the document is valid against the bundled 2020-12 meta-schema;
//! 4. every `$ref` and `$dynamicRef` at a schema position starts with `#`
//!    ([`external_references`]).
//!
//! The validator is built for draft 2020-12, with format validation off (`format` is an
//! annotation only), and with a retriever that refuses every URI, so no reference is ever
//! fetched: the crate is compiled without its HTTP and file resolvers, and a reference the walk
//! does not visit fails the build instead of being retrieved.

use std::fmt;

use jsonschema::{Draft, Retrieve, Uri, Validator};
use serde::Serialize;
use serde_json::Value;

/// The one dialect a kind schema may declare in `$schema`.
pub const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// The keywords whose value is one subschema.
const SINGLE: &[&str] = &[
    "items",
    "contains",
    "additionalProperties",
    "propertyNames",
    "if",
    "then",
    "else",
    "not",
    "unevaluatedItems",
    "unevaluatedProperties",
    "contentSchema",
];

/// The keywords whose value is an array of subschemas.
const ARRAYS: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems"];

/// The keywords whose value maps names to subschemas.
const MAPS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "dependentSchemas",
];

/// The reference keywords whose value must start with `#`.
const REFERENCES: &[&str] = &["$ref", "$dynamicRef"];

/// A `$ref` or `$dynamicRef` in a schema: where the keyword is and its value as written.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct SchemaReference {
    /// The JSON pointer of the keyword inside the schema, such as `/properties/a/$ref`.
    pub pointer: String,
    /// The reference as written.
    pub value: String,
}

impl SchemaReference {
    /// The reference `value` held by the keyword at `pointer`.
    pub fn new(pointer: impl Into<String>, value: impl Into<String>) -> SchemaReference {
        SchemaReference {
            pointer: pointer.into(),
            value: value.into(),
        }
    }
}

impl fmt::Display for SchemaReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` at `{}`", self.value, self.pointer)
    }
}

/// Why a schema did not compile.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SchemaError {
    /// The bytes are not JSON.
    NotJson(String),
    /// The root `$schema` names another dialect than [`DIALECT`].
    OtherDialect(String),
    /// The document is not valid against the 2020-12 meta-schema; each violation as text.
    NotValid(Vec<String>),
    /// References that do not start with `#`, every one found.
    ExternalReferences(Vec<SchemaReference>),
    /// The validator could not be built, a refused retrieval included.
    Build(String),
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchemaError::NotJson(why) => write!(f, "the schema is not JSON: {why}"),
            SchemaError::OtherDialect(dialect) => write!(
                f,
                "the schema declares `$schema: {dialect}`, and a kind schema is JSON Schema \
                 2020-12, `{DIALECT}`"
            ),
            SchemaError::NotValid(violations) => write!(
                f,
                "the schema is not a valid JSON Schema 2020-12 document: {}",
                violations.join("; ")
            ),
            SchemaError::ExternalReferences(references) => {
                let references: Vec<String> = references.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "the schema refers outside itself: {}",
                    references.join(", ")
                )
            }
            SchemaError::Build(why) => write!(f, "the schema does not build: {why}"),
        }
    }
}

impl std::error::Error for SchemaError {}

/// One way a value fails a schema: where in the value, and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The JSON pointer of the failing part of the value; empty for the value itself.
    pub instance_path: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.instance_path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.instance_path, self.message)
        }
    }
}

/// A compiled kind schema: a JSON Schema 2020-12 document that refers only inside itself.
pub struct PinnedSchema {
    validator: Validator,
}

impl fmt::Debug for PinnedSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedSchema").finish_non_exhaustive()
    }
}

impl PinnedSchema {
    /// Compiles the schema file `bytes`, running the four checks of the module in order.
    pub fn compile(bytes: &[u8]) -> Result<PinnedSchema, SchemaError> {
        let schema: Value = serde_json::from_slice(bytes)
            .map_err(|error| SchemaError::NotJson(error.to_string()))?;
        PinnedSchema::from_value(&schema)
    }

    /// Compiles the parsed schema `schema`, running checks 2 to 4 of the module in order.
    pub fn from_value(schema: &Value) -> Result<PinnedSchema, SchemaError> {
        if let Some(dialect) = schema.get("$schema")
            && !matches!(dialect.as_str(), Some(text) if text.trim_end_matches('#') == DIALECT)
        {
            let written = dialect
                .as_str()
                .map_or_else(|| dialect.to_string(), str::to_owned);
            return Err(SchemaError::OtherDialect(written));
        }
        let meta = jsonschema::draft202012::meta::validator();
        let violations: Vec<String> = meta
            .iter_errors(schema)
            .map(|error| error.to_string())
            .collect();
        if !violations.is_empty() {
            return Err(SchemaError::NotValid(violations));
        }
        let external = external_references(schema);
        if !external.is_empty() {
            return Err(SchemaError::ExternalReferences(external));
        }
        let validator = build(schema).map_err(SchemaError::Build)?;
        Ok(PinnedSchema { validator })
    }

    /// Validates `value`, returning every violation when it does not match.
    pub fn validate(&self, value: &Value) -> Result<(), Vec<Violation>> {
        let violations: Vec<Violation> = self
            .validator
            .iter_errors(value)
            .map(|error| Violation {
                instance_path: error.instance_path().to_string(),
                message: error.to_string(),
            })
            .collect();
        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }
}

/// A retriever that refuses every URI.
struct RefuseEvery;

impl Retrieve for RefuseEvery {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("a kind schema refers only inside itself, never to `{uri}`").into())
    }
}

/// Builds the validator of `schema`: draft 2020-12, format validation off, every retrieval
/// refused.
fn build(schema: &Value) -> Result<Validator, String> {
    build_with(schema, RefuseEvery)
}

/// Builds the validator of `schema` as [`build`] does, with `retriever` in place of
/// [`RefuseEvery`].
fn build_with(schema: &Value, retriever: impl Retrieve + 'static) -> Result<Validator, String> {
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(false)
        .with_retriever(retriever)
        .build(schema)
        .map_err(|error| error.to_string())
}

/// Every `$ref` and `$dynamicRef` at a schema position of `schema` whose value does not start
/// with `#`, with the JSON pointer of the keyword, in walk order.
///
/// The walk visits the root and the subschemas of the 2020-12 applicators: the single-subschema
/// keywords, `allOf`, `anyOf`, `oneOf` and `prefixItems`, and `properties`,
/// `patternProperties`, `$defs` and `dependentSchemas`. Data under `enum`, `const`, `default`
/// and `examples`, property names, and unknown keywords are not walked.
pub fn external_references(schema: &Value) -> Vec<SchemaReference> {
    let mut found = Vec::new();
    walk(schema, "", &mut found);
    found
}

/// `token` escaped as one JSON pointer token.
fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn walk(schema: &Value, pointer: &str, found: &mut Vec<SchemaReference>) {
    let Value::Object(object) = schema else {
        return;
    };
    for keyword in REFERENCES {
        if let Some(Value::String(value)) = object.get(*keyword)
            && !value.starts_with('#')
        {
            found.push(SchemaReference::new(
                format!("{pointer}/{}", escape(keyword)),
                value.clone(),
            ));
        }
    }
    for (keyword, value) in object {
        let at = format!("{pointer}/{}", escape(keyword));
        if SINGLE.contains(&keyword.as_str()) {
            walk(value, &at, found);
        } else if ARRAYS.contains(&keyword.as_str()) {
            for (index, item) in value.as_array().into_iter().flatten().enumerate() {
                walk(item, &format!("{at}/{index}"), found);
            }
        } else if MAPS.contains(&keyword.as_str()) {
            for (name, item) in value.as_object().into_iter().flatten() {
                walk(item, &format!("{at}/{}", escape(name)), found);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// A retriever that records every URI it is asked for and refuses it.
    struct Recording(Arc<Mutex<Vec<String>>>);

    impl Retrieve for Recording {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            self.0.lock().unwrap().push(uri.as_str().to_owned());
            Err("refused".into())
        }
    }

    fn compile(schema: &Value) -> Result<PinnedSchema, SchemaError> {
        PinnedSchema::from_value(schema)
    }

    #[test]
    fn the_retriever_refuses_a_reference_the_walk_never_saw() {
        let schema = json!({ "$ref": "https://example.com/a.json" });
        assert!(build(&schema).is_err());
        let asked = Arc::new(Mutex::new(Vec::new()));
        assert!(build_with(&schema, Recording(asked.clone())).is_err());
        assert_eq!(
            *asked.lock().unwrap(),
            vec!["https://example.com/a.json".to_owned()],
            "the build asks the given retriever, and only it, for the outside reference"
        );
        let under_definitions = json!({
            "$ref": "#/definitions/x",
            "definitions": { "x": { "$ref": "https://example.com/a.json" } },
        });
        assert!(external_references(&under_definitions).is_empty());
        assert!(matches!(
            compile(&under_definitions),
            Err(SchemaError::Build(_))
        ));
    }

    #[test]
    fn the_walk_returns_the_pointer_and_value_of_each_outside_reference() {
        let schema = json!({
            "$defs": { "a/b": { "$ref": "other.json#/x" } },
            "properties": {
                "p": { "$ref": "#/$defs/a~1b" },
                "q": { "items": { "$dynamicRef": "https://example.com/m" } },
            },
            "allOf": [{ "$ref": "file:///etc/hosts" }],
        });
        let mut found = external_references(&schema);
        found.sort();
        assert_eq!(
            found,
            vec![
                SchemaReference::new("/$defs/a~1b/$ref", "other.json#/x"),
                SchemaReference::new("/allOf/0/$ref", "file:///etc/hosts"),
                SchemaReference::new("/properties/q/items/$dynamicRef", "https://example.com/m"),
            ]
        );
    }

    #[test]
    fn data_that_mentions_ref_is_not_walked() {
        let schema = json!({
            "properties": { "$ref": { "type": "string" } },
            "enum": [{ "$ref": "https://example.com/a.json" }],
            "default": { "$ref": "x.json" },
            "x-unknown": { "$ref": "y.json" },
        });
        assert!(external_references(&schema).is_empty());
    }

    #[test]
    fn format_is_an_annotation_only() {
        let schema = compile(&json!({ "type": "string", "format": "email" })).unwrap();
        assert!(schema.validate(&json!("not an email")).is_ok());
    }

    #[test]
    fn the_dialect_is_2020_12_or_absent() {
        for dialect in [DIALECT, "https://json-schema.org/draft/2020-12/schema#"] {
            assert!(compile(&json!({ "$schema": dialect })).is_ok(), "{dialect}");
        }
        assert!(compile(&json!({ "type": "object" })).is_ok());
        assert!(matches!(
            compile(&json!({ "$schema": "http://json-schema.org/draft-07/schema#" })),
            Err(SchemaError::OtherDialect(_))
        ));
    }

    #[test]
    fn a_document_the_meta_schema_refuses_is_not_valid() {
        assert!(matches!(
            compile(&json!({ "type": 12 })),
            Err(SchemaError::NotValid(violations)) if !violations.is_empty()
        ));
        assert!(matches!(
            PinnedSchema::compile(b"{ not json"),
            Err(SchemaError::NotJson(_))
        ));
    }
}
