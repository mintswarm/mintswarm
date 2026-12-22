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
//!
//! Every automaton a `pattern` or a `patternProperties` key builds holds at most
//! [`MAX_PATTERN_SIZE`] bytes, or the schema does not build. The library builds each part of a
//! pattern with leading lookaheads without a limit of its own, so each part is first built alone
//! under the limit ([`check_pattern_parts`]).

use std::fmt;

use jsonschema::{Draft, PatternOptions, Retrieve, Uri, Validator};
use serde::Serialize;
use serde_json::{Value, json};

/// The most bytes one automaton built from a schema's pattern may hold, in the `regex` crate's
/// size and lazy-DFA limits. It bounds the memory a short pattern such as `b{200000}` takes once
/// built; a plain pattern such as `^[a-z]{1,100}$` builds a few KB.
pub const MAX_PATTERN_SIZE: usize = 1_000_000;

/// The most bytes of pointers and values [`external_references`] keeps, with
/// [`REFERENCE_TEXT`] more counted for each; the first reference is always kept.
const MAX_REFERENCES_TEXT: usize = 10_000_000;

/// The bytes counted for each outside reference besides its pointer and value.
const REFERENCE_TEXT: usize = 100;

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
        check_pattern_parts(schema)?;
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
/// [`RefuseEvery`]. Patterns are built with the library's default engine, fancy-regex, each
/// automaton under [`MAX_PATTERN_SIZE`].
fn build_with(schema: &Value, retriever: impl Retrieve + 'static) -> Result<Validator, String> {
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(false)
        .with_pattern_options(
            PatternOptions::fancy_regex()
                .size_limit(MAX_PATTERN_SIZE)
                .dfa_size_limit(MAX_PATTERN_SIZE),
        )
        .with_retriever(retriever)
        .build(schema)
        .map_err(|error| error.to_string())
}

/// Whether the one-pattern schema of `part` builds under [`MAX_PATTERN_SIZE`], with the `regex`
/// engine or, failing that, with fancy-regex.
fn part_builds(part: &str) -> bool {
    let schema = json!({ "pattern": part });
    let options = || {
        jsonschema::options()
            .with_draft(Draft::Draft202012)
            .should_validate_formats(false)
            .with_retriever(RefuseEvery)
    };
    let regex = options()
        .with_pattern_options(
            PatternOptions::regex()
                .size_limit(MAX_PATTERN_SIZE)
                .dfa_size_limit(MAX_PATTERN_SIZE),
        )
        .build(&schema);
    regex.is_ok()
        || options()
            .with_pattern_options(
                PatternOptions::fancy_regex()
                    .size_limit(MAX_PATTERN_SIZE)
                    .dfa_size_limit(MAX_PATTERN_SIZE),
            )
            .build(&schema)
            .is_ok()
}

/// Refuses a `pattern` at a schema position of `schema` that has leading lookaheads,
/// `^(?=X1)...(?=Xn)Z`, and a part that builds under neither engine within
/// [`MAX_PATTERN_SIZE`].
///
/// The library builds each such part with the `regex` crate and no size limit. The parts are
/// split here with the library's own `split_leading_lookaheads`, which `jsonschema-regex` exports
/// and which moves with `jsonschema`, and each is built alone first, and freed before the next. A
/// part the library builds with the `regex` crate is regular, and a regular part that builds under
/// the limit with either engine gives the same automaton, so the library's own build of it fits
/// too. A part only fancy-regex accepts fails the library's `regex` build, which then builds the
/// whole pattern under the limit.
fn check_pattern_parts(schema: &Value) -> Result<(), SchemaError> {
    let mut stack = vec![schema];
    while let Some(schema) = stack.pop() {
        let Value::Object(object) = schema else {
            continue;
        };
        if let Some(Value::String(pattern)) = object.get("pattern")
            && let Some(parts) = jsonschema_regex::split_leading_lookaheads(pattern)
            && let Some(part) = parts.iter().find(|part| !part_builds(part))
        {
            return Err(SchemaError::Build(format!(
                "the part `{part}` of the pattern `{pattern}` does not build within \
                 {MAX_PATTERN_SIZE} bytes"
            )));
        }
        for (keyword, value) in object {
            if SINGLE.contains(&keyword.as_str()) {
                stack.push(value);
            } else if ARRAYS.contains(&keyword.as_str()) {
                stack.extend(value.as_array().into_iter().flatten());
            } else if MAPS.contains(&keyword.as_str()) {
                stack.extend(value.as_object().into_iter().flat_map(|map| map.values()));
            }
        }
    }
    Ok(())
}

/// Every `$ref` and `$dynamicRef` at a schema position of `schema` whose value does not start
/// with `#`, with the JSON pointer of the keyword, in walk order.
///
/// The walk visits the root and the subschemas of the 2020-12 applicators: the single-subschema
/// keywords, `allOf`, `anyOf`, `oneOf` and `prefixItems`, and `properties`,
/// `patternProperties`, `$defs` and `dependentSchemas`. Data under `enum`, `const`, `default`
/// and `examples`, property names, and unknown keywords are not walked.
///
/// It stops once the pointers and values found pass [`MAX_REFERENCES_TEXT`] bytes, with
/// [`REFERENCE_TEXT`] more counted for each; the first is always kept.
pub fn external_references(schema: &Value) -> Vec<SchemaReference> {
    let mut found = Found::default();
    walk(schema, &mut String::new(), &mut found);
    found.references
}

/// The outside references found so far, and the text they hold.
#[derive(Default)]
struct Found {
    references: Vec<SchemaReference>,
    text: usize,
    full: bool,
}

impl Found {
    /// Keeps `reference` while the text found stays within [`MAX_REFERENCES_TEXT`].
    fn push(&mut self, reference: SchemaReference) {
        let text = self
            .text
            .saturating_add(reference.pointer.len() + reference.value.len() + REFERENCE_TEXT);
        if text > MAX_REFERENCES_TEXT && !self.references.is_empty() {
            self.full = true;
            return;
        }
        self.text = text;
        self.references.push(reference);
    }
}

/// `token` escaped as one JSON pointer token.
fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Walks `schema` at `pointer`, which it restores before it returns.
fn walk(schema: &Value, pointer: &mut String, found: &mut Found) {
    let Value::Object(object) = schema else {
        return;
    };
    if found.full {
        return;
    }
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
        let length = pointer.len();
        pointer.push('/');
        pointer.push_str(&escape(keyword));
        if SINGLE.contains(&keyword.as_str()) {
            walk(value, pointer, found);
        } else if ARRAYS.contains(&keyword.as_str()) {
            for (index, item) in value.as_array().into_iter().flatten().enumerate() {
                let at = pointer.len();
                pointer.push_str(&format!("/{index}"));
                walk(item, pointer, found);
                pointer.truncate(at);
            }
        } else if MAPS.contains(&keyword.as_str()) {
            for (name, item) in value.as_object().into_iter().flatten() {
                let at = pointer.len();
                pointer.push('/');
                pointer.push_str(&escape(name));
                walk(item, pointer, found);
                pointer.truncate(at);
            }
        }
        pointer.truncate(length);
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
    fn a_pattern_builds_within_the_size_limit() {
        let pattern = |pattern: &str| compile(&json!({ "type": "string", "pattern": pattern }));
        assert!(matches!(
            pattern("x?b{200000}y"),
            Err(SchemaError::Build(_))
        ));
        assert!(pattern("^[a-z]{1,100}$").is_ok());
    }

    #[test]
    fn each_leading_lookahead_builds_within_the_size_limit() {
        let pattern = |pattern: &str| compile(&json!({ "type": "string", "pattern": pattern }));
        assert!(matches!(
            pattern("^(?=[a-z]?b{300000}[xy])x"),
            Err(SchemaError::Build(_))
        ));
        let ten = format!("^{}x", "(?=[a-z]?b{30000}[xy])".repeat(10));
        assert!(pattern(&ten).is_ok());
        assert!(pattern("^(?=a)(?=b)(?<=x)y").is_ok());
    }

    #[test]
    fn outside_references_stop_after_their_text() {
        let key = "k".repeat(100_000);
        let refs: serde_json::Map<String, Value> = (0..200)
            .map(|index| (format!("p{index}"), json!({ "$ref": "x.json" })))
            .collect();
        let schema = json!({ "$defs": { key: { "properties": refs } } });
        let found = external_references(&schema);
        assert!(!found.is_empty() && found.len() < 200, "{}", found.len());
        assert!(found[0].pointer.starts_with("/$defs/k"));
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
