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

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::driver::{Ir, Namespace};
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

/// Compiles the schema of every kind of `namespace` that `files` serves, and returns the schemas
/// that compiled with every error found.
pub(super) fn check(
    ir: &Ir,
    namespace: &Namespace,
    files: &BTreeMap<String, ProgramFile>,
    imported: &BTreeSet<usize>,
) -> (BTreeMap<Name, KindSchema>, Vec<LoadError>) {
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
                    errors
                        .push(error(LoadErrorCode::ExternalRef, message).with_reference(reference));
                }
            }
            Err(problem) => {
                errors.push(error(LoadErrorCode::InvalidSchema, problem.to_string()));
            }
        }
    }
    (schemas, errors)
}
