//! Phase 1: every document, `pack.yaml` and entry deserialised on its own, so that each error
//! names its file and its entry.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::driver::{GivenPack, Ir, ParsedDocument};
use super::{
    EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, Origin, PackInput, SourceFile,
};
use crate::pipeline::document::{Import, PackManifest, PackName, PackWord, SemVer, Version};
use crate::pipeline::scalar::Name;

/// The file name of a pipeline pack's manifest.
pub(super) const MANIFEST: &str = "pack.yaml";

/// Phase 1: parses the project's documents, then each given pack's `pack.yaml` and documents,
/// into `ir.documents` and `ir.packs`.
pub(super) fn parse(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let mut errors = Vec::new();
    let mut documents = Vec::new();
    let mut packs = Vec::new();
    for (path, value) in &ir.input.project.documents {
        let file = SourceFile::project(path.clone());
        documents.extend(parse_document(file, None, value, &mut errors));
    }
    for (index, pack) in ir.input.packs.iter().enumerate() {
        let origin = pack_origin(pack, index);
        let file = SourceFile {
            origin: origin.clone(),
            path: MANIFEST.to_owned(),
        };
        if let Some(manifest) = parse_manifest(&file, &pack.manifest, &mut errors) {
            packs.push(GivenPack {
                owner: pack.owner.clone(),
                file,
                manifest,
                input: index,
            });
        }
        for (path, value) in &pack.documents {
            let file = SourceFile {
                origin: origin.clone(),
                path: path.clone(),
            };
            documents.extend(parse_document(file, Some(index), value, &mut errors));
        }
    }
    ir.documents.extend(documents);
    ir.packs.extend(packs);
    errors
}

/// A given pack's origin, from its owner and its `pack.yaml`'s `name` and `version` read on
/// their own, so that its files are named even when the rest of the `pack.yaml` is refused.
fn pack_origin(pack: &PackInput, index: usize) -> Origin {
    let field = |key: &str| pack.manifest.get(key).and_then(Value::as_str);
    let name = field("name").and_then(|name| PackWord::parse(name).ok());
    let version = field("version").and_then(|version| SemVer::parse(version).ok());
    match (name, version) {
        (Some(name), Some(version)) => Origin::Pack {
            name: PackName {
                owner: pack.owner.clone(),
                pack: name,
            },
            version,
        },
        _ => Origin::UnreadPack {
            owner: pack.owner.clone(),
            index,
        },
    }
}

fn parse_manifest(
    file: &SourceFile,
    value: &Value,
    errors: &mut Vec<LoadError>,
) -> Option<PackManifest> {
    if !value.is_object() {
        errors.push(LoadError::new(
            LoadErrorCode::NotAMapping,
            file.clone(),
            "a `pack.yaml` is a mapping",
        ));
        return None;
    }
    let entry = EntryRef::new(EntryCategory::Manifest, MANIFEST);
    read(file, entry, value, errors)
}

/// Deserialises `value` as a `T`, or records an `invalid_entry` error naming `entry`.
fn read<T: DeserializeOwned>(
    file: &SourceFile,
    entry: EntryRef,
    value: &Value,
    errors: &mut Vec<LoadError>,
) -> Option<T> {
    match serde_json::from_value(value.clone()) {
        Ok(read) => Some(read),
        Err(e) => {
            errors.push(
                LoadError::new(LoadErrorCode::InvalidEntry, file.clone(), e.to_string())
                    .with_entry(entry),
            );
            None
        }
    }
}

/// Deserialises a section's named entries one by one into `into`.
fn read_entries<T: DeserializeOwned>(
    file: &SourceFile,
    category: EntryCategory,
    entries: &Map<String, Value>,
    into: &mut BTreeMap<Name, T>,
    errors: &mut Vec<LoadError>,
) {
    for (key, value) in entries {
        let entry = EntryRef::new(category, key.clone());
        let name = match Name::parse(key) {
            Ok(name) => name,
            Err(e) => {
                errors.push(
                    LoadError::new(LoadErrorCode::InvalidEntry, file.clone(), e.to_string())
                        .with_entry(entry),
                );
                continue;
            }
        };
        if let Some(read) = read(file, entry, value, errors) {
            into.insert(name, read);
        }
    }
}

/// Parses one definitions document, recording every error it holds. `None` when it is not a
/// mapping.
fn parse_document(
    file: SourceFile,
    pack: Option<usize>,
    value: &Value,
    errors: &mut Vec<LoadError>,
) -> Option<ParsedDocument> {
    let Some(map) = value.as_object() else {
        errors.push(LoadError::new(
            LoadErrorCode::NotAMapping,
            file,
            "a definitions document is a mapping",
        ));
        return None;
    };
    let mut document = ParsedDocument::empty(file.clone(), pack);
    match map.get("version") {
        None => errors.push(LoadError::new(
            LoadErrorCode::MissingVersion,
            file.clone(),
            "a definitions document has `version`",
        )),
        Some(version) => {
            let entry = EntryRef::new(EntryCategory::Version, "version");
            let _: Option<Version> = read(&file, entry, version, errors);
        }
    }
    for (key, value) in map {
        let category = match key.as_str() {
            "version" => continue,
            "agents" => Some(EntryCategory::Agent),
            "artefacts" => Some(EntryCategory::Kind),
            "actions" => Some(EntryCategory::Action),
            "pipelines" => Some(EntryCategory::Pipeline),
            "imports" => None,
            _ => {
                errors.push(
                    LoadError::new(
                        LoadErrorCode::UnknownKey,
                        file.clone(),
                        format!("`{key}` is not a top-level key of a definitions document"),
                    )
                    .with_entry(EntryRef::new(EntryCategory::Section, key.clone())),
                );
                continue;
            }
        };
        let section = EntryRef::new(EntryCategory::Section, key.clone());
        let Some(category) = category else {
            parse_imports(&file, section, value, &mut document.imports, errors);
            continue;
        };
        let Some(entries) = value.as_object() else {
            errors.push(
                LoadError::new(
                    LoadErrorCode::InvalidEntry,
                    file.clone(),
                    format!("`{key}` is a mapping of named entries"),
                )
                .with_entry(section),
            );
            continue;
        };
        match category {
            EntryCategory::Agent => {
                read_entries(&file, category, entries, &mut document.agents, errors)
            }
            EntryCategory::Kind => {
                read_entries(&file, category, entries, &mut document.kinds, errors)
            }
            EntryCategory::Action => {
                read_entries(&file, category, entries, &mut document.actions, errors)
            }
            _ => read_entries(&file, category, entries, &mut document.pipelines, errors),
        }
    }
    Some(document)
}

fn parse_imports(
    file: &SourceFile,
    section: EntryRef,
    value: &Value,
    into: &mut Vec<Import>,
    errors: &mut Vec<LoadError>,
) {
    let Some(items) = value.as_array() else {
        errors.push(
            LoadError::new(
                LoadErrorCode::InvalidEntry,
                file.clone(),
                "`imports` is a list",
            )
            .with_entry(section),
        );
        return;
    };
    for (index, item) in items.iter().enumerate() {
        let name = item
            .get("pack")
            .and_then(Value::as_str)
            .map_or_else(|| format!("imports[{index}]"), str::to_owned);
        let entry = EntryRef::new(EntryCategory::Import, name);
        if let Some(import) = read(file, entry, item, errors) {
            into.push(import);
        }
    }
}
