//! Phase 2's kind schema check: every namespace kind whose `frontmatter.schema` file is served is
//! read from its origin's bytes, checked against its listing's sha256, and compiled with
//! [`PinnedSchema`], so a schema that is not JSON Schema 2020-12 or refers outside itself fails to
//! load.
//!
//! An error about the schema's bytes or content (`digest_mismatch`, `invalid_schema`,
//! `external_ref`) names the schema file as its file, the kind as its entry, and the document that
//! defines the kind as a related place; each `external_ref` carries its
//! [`SchemaReference`](crate::pipeline::schema::SchemaReference). A
//! served schema whose bytes the input does not hold is `missing_file` on the defining document,
//! with the schema file as a related place. A schema the listing does not serve is left to the
//! file resolution, which reports it as `missing_file`.
//!
//! Each kind pays from the load's budget for its schema file, [`SCHEMA_BYTE`] units a byte, before
//! the file is hashed and parsed, and then [`PATTERN_PART`] units for each pattern of the parsed
//! file and each `(` and backreference in it, before the schema is checked or built: a kind that
//! shares a file with others pays for it again, since each is parsed and built on its own.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::driver::{Ir, Namespace};
use super::limits::{Budget, Findings, PATTERN_PART, SCHEMA_BYTE, Work};
use super::program::{FileOrigin, ProgramFile};
use super::{EntryCategory, EntryRef, LoadError, LoadErrorCode, Origin, SourceFile};
use crate::digest::sha256_hex;
use crate::pipeline::agent::FrontmatterDecl;
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;
use crate::pipeline::schema::{PinnedSchema, SchemaError};

/// A kind's compiled schema: the file that serves it, and its parsed value.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct KindSchema {
    /// The file that serves it.
    pub file: SourceFile,
    /// Its parsed value.
    pub schema: Value,
}

/// The file `served` names, as a [`SourceFile`].
fn source_file(served: &ProgramFile) -> SourceFile {
    let origin = match &served.origin {
        FileOrigin::Project => Origin::Project,
        FileOrigin::Pack { name, version } => Origin::Pack {
            name: name.clone(),
            version: *version,
        },
    };
    SourceFile {
        origin,
        path: served.path.clone(),
    }
}

/// The bytes of `served`, from the input of the origin that serves it; `None` when the input
/// holds none.
fn bytes<'a>(ir: &'a Ir, imported: &BTreeSet<usize>, served: &ProgramFile) -> Option<&'a [u8]> {
    let contents = match &served.origin {
        FileOrigin::Project => &ir.input.project.contents,
        FileOrigin::Pack { name, version } => {
            let given = ir.packs.iter().find(|given| {
                imported.contains(&given.input)
                    && given.owner == name.owner
                    && given.manifest.name == name.pack
                    && given.manifest.version == *version
            })?;
            &ir.input.packs.get(given.input)?.contents
        }
    };
    contents.get(&served.path).map(Vec::as_slice)
}

/// The patterns of `schema` and the units each costs: every string under a `pattern` key and every
/// key of a `patternProperties` mapping, wherever it stands, each [`PATTERN_PART`] units and as
/// many more for each `(` and each backreference, a `\` followed by a digit or by `k<`.
fn pattern_units(schema: &Value) -> u64 {
    let price = |pattern: &str| {
        let groups = pattern.matches('(').count();
        let bytes = pattern.as_bytes();
        let backreferences = (0..bytes.len())
            .filter(|&at| {
                bytes[at] == b'\\'
                    && match bytes.get(at + 1) {
                        Some(next) if next.is_ascii_digit() => true,
                        Some(b'k') => bytes.get(at + 2) == Some(&b'<'),
                        _ => false,
                    }
            })
            .count();
        PATTERN_PART.saturating_mul(1 + (groups + backreferences) as u64)
    };
    let mut units: u64 = 0;
    let mut stack = vec![schema];
    while let Some(value) = stack.pop() {
        match value {
            Value::Array(items) => stack.extend(items),
            Value::Object(object) => {
                for (key, value) in object {
                    match (key.as_str(), value) {
                        ("pattern", Value::String(pattern)) => {
                            units = units.saturating_add(price(pattern));
                        }
                        ("patternProperties", Value::Object(patterns)) => {
                            for pattern in patterns.keys() {
                                units = units.saturating_add(price(pattern));
                            }
                        }
                        _ => {}
                    }
                    stack.push(value);
                }
            }
            _ => {}
        }
    }
    units
}

/// Compiles the schema of every kind of `namespace` that `files` serves, and returns the schemas
/// that compiled with every error found; `Err` with the one `expansion_too_large` once the budget
/// is spent.
pub(super) fn check(
    ir: &Ir,
    namespace: &Namespace,
    files: &BTreeMap<String, ProgramFile>,
    imported: &BTreeSet<usize>,
    budget: &mut Budget,
    findings: &mut Findings,
) -> Result<(BTreeMap<Name, KindSchema>, Vec<LoadError>), Option<LoadError>> {
    let mut schemas = BTreeMap::new();
    let mut errors = Vec::new();
    for (name, defined) in &namespace.kinds {
        let Some(FrontmatterDecl::Schema(reference)) = &defined.value.frontmatter else {
            continue;
        };
        let Some(served) = files.get(&reference.to_string()) else {
            continue;
        };
        let entry = EntryRef::new(EntryCategory::Kind, name.as_str());
        let schema_file = source_file(served);
        let defining = vec![(defined.file.clone(), CallPath(Vec::new()))];
        let Some(bytes) = bytes(ir, imported, served) else {
            errors.push(
                LoadError::new(
                    LoadErrorCode::MissingFile,
                    defined.file.clone(),
                    format!("the input holds no bytes of `{reference}`"),
                )
                .with_entry(entry)
                .with_related(vec![(schema_file, CallPath(Vec::new()))]),
            );
            continue;
        };
        let error = |code: LoadErrorCode, message: String| {
            LoadError::new(code, schema_file.clone(), message)
                .with_entry(entry.clone())
                .with_related(defining.clone())
        };
        let no_path = CallPath(Vec::new());
        if !budget.spend(SCHEMA_BYTE.saturating_mul(bytes.len() as u64)) {
            return Err(budget.refusal(Work::Resolving, &defined.file, Some(&entry), &no_path));
        }
        if sha256_hex(bytes) != served.sha256 {
            errors.push(error(
                LoadErrorCode::DigestMismatch,
                format!(
                    "the bytes of `{reference}` do not hash to the sha256 its listing gives, {}",
                    served.sha256
                ),
            ));
            continue;
        }
        let schema: Value = match serde_json::from_slice(bytes) {
            Ok(schema) => schema,
            Err(why) => {
                let problem = SchemaError::NotJson(why.to_string());
                errors.push(error(LoadErrorCode::InvalidSchema, problem.to_string()));
                continue;
            }
        };
        if !budget.spend(pattern_units(&schema)) {
            return Err(budget.refusal(Work::Resolving, &defined.file, Some(&entry), &no_path));
        }
        match PinnedSchema::from_value(&schema) {
            Ok(_) => {
                schemas.insert(
                    name.clone(),
                    KindSchema {
                        file: schema_file.clone(),
                        schema,
                    },
                );
            }
            Err(SchemaError::ExternalReferences(references)) => {
                for reference in references {
                    let message = format!(
                        "`{}` does not start with `#`: a kind schema refers only inside itself",
                        reference.value
                    );
                    findings.push(
                        &mut errors,
                        error(LoadErrorCode::ExternalRef, message).with_reference(reference),
                    );
                }
            }
            Err(problem) => {
                errors.push(error(LoadErrorCode::InvalidSchema, problem.to_string()));
            }
        }
    }
    Ok((schemas, errors))
}
