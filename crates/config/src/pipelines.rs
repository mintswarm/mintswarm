//! Reads a definitions directory and a directory of pipeline packs into the pipeline loader's
//! input, each YAML file through [`parse_yaml`], and builds the loader's context from a project's
//! config ([`LoadContextFromConfig`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::pipeline::load::{
    DocumentSet, LoadContext, PackInput, RepositorySettings, ResolvedSettings, document_set,
};
use mintswarm_domain::pipeline::{FormError, PackWord};
use serde_json::Value;

use crate::homes::{DocumentKind, Lookup, home_of};
use crate::{ProjectConfig, parse_yaml};

/// The one builder of the pipeline loader's [`LoadContext`] from a parsed project config, which
/// the pin and the `check` tool use; the agent capabilities extend it with what they read from
/// the config.
pub trait LoadContextFromConfig {
    /// The context of `config`: its tracker action names are the keys of `tracker.actions` as
    /// the config writes them, the union of the `actions` of `settings.yaml` and of each present
    /// repository settings document, which the split divides `tracker.actions` between; its
    /// settings tree, which `$setting.<path>` references name, is `settings.yaml` as read.
    ///
    /// Its resolved settings, which the compiled program holds, are read from `settings.yaml` and
    /// from each repository document, `repositories/<repo-key>.yaml`: `pipeline.agent`,
    /// `pipeline.non_production` and every key of the `pipeline.gates` mapping, each kept only
    /// from the document the home table homes it in, so `pipeline.gates.agent` comes from
    /// `settings.yaml` through `pipeline.<stage>.agent`. A null value counts as absent, and a
    /// repository whose document holds none of its keys is left out.
    fn from_config(config: &ProjectConfig) -> LoadContext;
}

impl LoadContextFromConfig for LoadContext {
    fn from_config(config: &ProjectConfig) -> LoadContext {
        let mut names = BTreeSet::new();
        let mut add = |block: Option<&Value>| {
            if let Some(Value::Object(actions)) = block {
                names.extend(actions.keys().cloned());
            }
        };
        add(config.settings().value().get("actions"));
        for (_, settings) in config.repository_settings_documents() {
            if let Some(document) = &settings.document {
                add(document.value().get("actions"));
            }
        }
        let mut resolved = ResolvedSettings::default();
        let settings = Homed::of(config.settings().value(), DocumentKind::Settings);
        resolved.agent = settings.agent;
        resolved.gates = settings.gates;
        for (key, document) in config.repositories() {
            let homed = Homed::of(document.value(), DocumentKind::Repository);
            let mut repository = RepositorySettings::default();
            repository.non_production = homed.non_production;
            repository.gates = homed.gates;
            if !repository.is_empty() {
                resolved.repositories.insert(key.clone(), repository);
            }
        }
        LoadContext::default()
            .with_tracker_actions(names)
            .with_settings(config.settings().value().clone())
            .with_resolved_settings(resolved)
    }
}

/// The resolved keys one document holds, each kept only when the home table homes it in that
/// document and its value is not null.
struct Homed {
    /// `pipeline.agent`.
    agent: Option<Value>,
    /// `pipeline.non_production`.
    non_production: Option<Value>,
    /// The keys of `pipeline.gates`.
    gates: BTreeMap<String, Value>,
}

impl Homed {
    /// The resolved keys of `value`, a document of `kind`.
    fn of(value: &Value, kind: DocumentKind) -> Homed {
        let pipeline = value.get("pipeline");
        let kept =
            |path: &[&str], value: &Value| !value.is_null() && home_of(path) == Lookup::Home(kind);
        let leaf = |key: &str| {
            pipeline
                .and_then(|pipeline| pipeline.get(key))
                .filter(|value| kept(&["pipeline", key], value))
                .cloned()
        };
        let gates = pipeline
            .and_then(|pipeline| pipeline.get("gates"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(key, value)| kept(&["pipeline", "gates", key], value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        Homed {
            agent: leaf("agent"),
            non_production: leaf("non_production"),
            gates,
        }
    }
}

/// The name of a git directory or file, which the walk never enters or lists.
const GIT: &str = ".git";

/// The file name of a pipeline pack's manifest.
const MANIFEST: &str = "pack.yaml";

/// A failure to read pipeline documents from disk.
#[derive(Debug, thiserror::Error)]
pub enum PipelinesReadError {
    /// A file or directory could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Io {
        /// The path that could not be read.
        path: PathBuf,
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// A file is not YAML that converts to JSON.
    #[error("{} is not YAML: {source}", path.display())]
    Yaml {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: crate::Error,
    },
    /// An owner directory under the packs directory whose name is not a pack word.
    #[error("{} does not name a pack owner: {source}", path.display())]
    Owner {
        /// The directory.
        path: PathBuf,
        /// Why.
        #[source]
        source: FormError,
    },
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> PipelinesReadError + '_ {
    move |source| PipelinesReadError::Io {
        path: path.to_owned(),
        source,
    }
}

/// The entries of `dir` that the walk keeps, sorted by name: neither `.git` nor a symbolic link,
/// each with its name and whether it is a directory.
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf, bool)>, PipelinesReadError> {
    let mut kept = Vec::new();
    for entry in fs::read_dir(dir).map_err(io(dir))? {
        let entry = entry.map_err(io(dir))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == GIT {
            continue;
        }
        let metadata = fs::symlink_metadata(&path).map_err(io(&path))?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            kept.push((name, path, true));
        } else if metadata.is_file() {
            kept.push((name, path, false));
        }
    }
    kept.sort();
    Ok(kept)
}

/// Every regular file under `root`, its relative `/` path to the lowercase hex sha256 of its
/// bytes. The walk follows no symbolic link, skips every entry named `.git`, and skips every
/// directory below the root that holds a `.git` entry: a nested repository or a worktree.
fn walk(root: &Path) -> Result<BTreeMap<String, String>, PipelinesReadError> {
    let mut listing = BTreeMap::new();
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for (name, path, is_dir) in entries(&dir)? {
            let relative = format!("{prefix}{name}");
            if !is_dir {
                let bytes = fs::read(&path).map_err(io(&path))?;
                listing.insert(relative, sha256_hex(&bytes));
            } else if fs::symlink_metadata(path.join(GIT)).is_err() {
                pending.push((path, format!("{relative}/")));
            }
        }
    }
    Ok(listing)
}

fn read_yaml(path: &Path) -> Result<Value, PipelinesReadError> {
    let text = fs::read_to_string(path).map_err(io(path))?;
    parse_yaml(&text).map_err(|source| PipelinesReadError::Yaml {
        path: path.to_owned(),
        source,
    })
}

/// Reads a definitions directory: its listing, each file with the sha256 of its bytes, and each
/// file of its document set ([`document_set`]).
pub fn read_definitions(dir: &Path) -> Result<DocumentSet, PipelinesReadError> {
    let listing = walk(dir)?;
    let documents = document_set(&listing)
        .into_iter()
        .map(|path| Ok((path.clone(), read_yaml(&dir.join(&path))?)))
        .collect::<Result<_, PipelinesReadError>>()?;
    Ok(DocumentSet { documents, listing })
}

/// Reads every pipeline pack under `dir`, laid out as `<dir>/<owner>/<pack>/`: its `pack.yaml`,
/// its listing, each file with the sha256 of its bytes, and each document its `documents` lists that is in the listing and ends in
/// `.yaml`. The loader reports the other listed documents.
pub fn read_packs(dir: &Path) -> Result<Vec<PackInput>, PipelinesReadError> {
    let mut packs = Vec::new();
    for (owner, owner_dir, is_dir) in entries(dir)? {
        if !is_dir {
            continue;
        }
        let owner = PackWord::parse(&owner).map_err(|source| PipelinesReadError::Owner {
            path: owner_dir.clone(),
            source,
        })?;
        for (_, pack_dir, is_dir) in entries(&owner_dir)? {
            if !is_dir {
                continue;
            }
            let manifest = read_yaml(&pack_dir.join(MANIFEST))?;
            let listing = walk(&pack_dir)?;
            let listed = manifest
                .get("documents")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|path| path.ends_with(".yaml") && listing.contains_key(*path));
            let documents = listed
                .map(|path| Ok((path.to_owned(), read_yaml(&pack_dir.join(path))?)))
                .collect::<Result<_, PipelinesReadError>>()?;
            packs.push(PackInput {
                owner: owner.clone(),
                manifest,
                documents,
                listing,
            });
        }
    }
    Ok(packs)
}
