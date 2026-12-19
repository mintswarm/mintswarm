//! Reads a definitions directory and a directory of pipeline packs into the pipeline loader's
//! input, each YAML file through [`parse_yaml`], and builds the loader's context from project
//! values. [`LoadContextFromConfig::from_documents`] builds the settings side of the context and
//! leaves the ceiling open: [`LoadContextFromConfig::from_config`] calls it with a parsed project
//! config's settings documents and adds the config's ceiling, and [`read_load_context`] calls it
//! with the documents of a settings directory, to which the `check` tool adds the ceiling that
//! [`read_ceiling`] gives.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::RepoKey;
use mintswarm_domain::permissions::Ceiling;
use mintswarm_domain::pipeline::load::{
    ContextCeiling, DocumentSet, LoadContext, PackInput, RepositorySettings, ResolvedSettings,
    document_set,
};
use mintswarm_domain::pipeline::{FormError, PackWord};
use serde_json::{Value, json};

use crate::homes::{Lookup, home_of};
use crate::{CONFIG_FILE, DocumentKind, HomeError, ProjectConfig, parse_yaml, split};

/// Builds the pipeline loader's [`LoadContext`] from project values. The pin takes all of it from
/// [`Self::from_config`]; the `check` tool takes the settings side from [`Self::from_documents`],
/// through [`read_load_context`], and the ceiling from [`read_ceiling`].
pub trait LoadContextFromConfig {
    /// The settings side of the context, of the settings documents and the repository documents,
    /// with the ceiling left open: its tracker action
    /// names are the union of the keys of the `actions` mapping of `settings` and of each of
    /// `repository_settings`, and its settings tree, which `$setting.<path>` references name, is
    /// `settings` as given.
    ///
    /// Its resolved settings, which the compiled program holds, are read from `settings` and from
    /// each of `repositories`, a repository document, `repositories/<repo-key>.yaml`, with its
    /// repo key: `pipeline.agent`, `pipeline.non_production` and every key of the
    /// `pipeline.gates` mapping, each kept only from the document the home table homes it in, so
    /// `pipeline.gates.agent` comes from `settings` through `pipeline.<stage>.agent`. A null value
    /// counts as absent, and a repository whose document holds none of its keys is left out.
    fn from_documents(
        settings: &Value,
        repository_settings: &[&Value],
        repositories: &[(RepoKey, &Value)],
    ) -> LoadContext;

    /// The context of `config`: its tracker action names are the keys of `tracker.actions` as
    /// the config writes them, the union of the `actions` of `settings.yaml` and of each present
    /// repository settings document, which the split divides `tracker.actions` between; its
    /// settings tree is `settings.yaml` as read, and its resolved settings come from
    /// `settings.yaml` and the repository documents. It is [`Self::from_documents`] over those
    /// documents, with the config's ceiling added: the one `ceiling.yaml` holds, or the open one
    /// when the project has none.
    fn from_config(config: &ProjectConfig) -> LoadContext;
}

impl LoadContextFromConfig for LoadContext {
    fn from_documents(
        settings: &Value,
        repository_settings: &[&Value],
        repositories: &[(RepoKey, &Value)],
    ) -> LoadContext {
        let mut names = BTreeSet::new();
        for document in std::iter::once(settings).chain(repository_settings.iter().copied()) {
            if let Some(Value::Object(actions)) = document.get("actions") {
                names.extend(actions.keys().cloned());
            }
        }
        let mut resolved = ResolvedSettings::default();
        let homed = Homed::of(settings, DocumentKind::Settings);
        resolved.agent = homed.agent;
        resolved.gates = homed.gates;
        for (key, document) in repositories {
            let homed = Homed::of(document, DocumentKind::Repository);
            let mut repository = RepositorySettings::default();
            repository.non_production = homed.non_production;
            repository.gates = homed.gates;
            if !repository.is_empty() {
                resolved.repositories.insert(key.clone(), repository);
            }
        }
        LoadContext::default()
            .with_tracker_actions(names)
            .with_settings(settings.clone())
            .with_resolved_settings(resolved)
    }

    fn from_config(config: &ProjectConfig) -> LoadContext {
        let repository_settings: Vec<&Value> = config
            .repository_settings_documents()
            .iter()
            .filter_map(|(_, settings)| settings.document.as_ref().map(|document| document.value()))
            .collect();
        let repositories: Vec<(RepoKey, &Value)> = config
            .repositories()
            .iter()
            .map(|(key, document)| (key.clone(), document.value()))
            .collect();
        LoadContext::from_documents(
            config.settings().value(),
            &repository_settings,
            &repositories,
        )
        .with_ceiling(ContextCeiling::Read(config.ceiling()))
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

/// The loader's context of the settings directory `dir`, by `load_project_config`'s
/// settings-shape rule, through [`LoadContextFromConfig::from_documents`]. The documents are
/// parsed as YAML, and their schema is not checked.
///
/// - When `dir` holds `settings.yaml`, the documents are that file and every `.yaml` file
///   directly under `dir/repository-settings/`, sorted by name.
/// - Otherwise `config` if given, or else `dir/config.yaml` parsed, is split through the homes
///   with no slug-to-role pairs: the settings tree is the split's `settings.yaml`, and the
///   tracker action names are the keys of the config's `tracker.actions`, App slugs mapped or
///   not. A split failure names `dir/config.yaml`.
/// - When neither file is there, it is [`PipelinesReadError::NoSettings`].
///
/// Its resolved settings hold the keys homed in `settings.yaml` only: the repository documents
/// live at the definitions location and carry the repo key in their name, neither of which a
/// settings directory gives.
pub fn read_load_context(
    dir: &Path,
    config: Option<&Value>,
) -> Result<LoadContext, PipelinesReadError> {
    let settings_path = dir.join(DocumentKind::Settings.template());
    if settings_path.is_file() {
        let settings = read_yaml(&settings_path)?;
        let repository_dir = Path::new(DocumentKind::RepositorySettings.template())
            .parent()
            .map(|parent| dir.join(parent))
            .unwrap_or_else(|| dir.to_owned());
        let mut repository_settings = Vec::new();
        if repository_dir.is_dir() {
            for (name, path, is_dir) in entries(&repository_dir)? {
                if !is_dir && name.ends_with(".yaml") {
                    repository_settings.push(read_yaml(&path)?);
                }
            }
        }
        let repository_settings: Vec<&Value> = repository_settings.iter().collect();
        return Ok(LoadContext::from_documents(
            &settings,
            &repository_settings,
            &[],
        ));
    }
    let config_path = dir.join(CONFIG_FILE);
    let read;
    let config = match config {
        Some(config) => config,
        None if config_path.is_file() => {
            read = read_yaml(&config_path)?;
            &read
        }
        None => {
            return Err(PipelinesReadError::NoSettings {
                dir: dir.to_owned(),
            });
        }
    };
    let documents = split(config, None).map_err(|source| PipelinesReadError::Split {
        path: config_path,
        source,
    })?;
    let settings = documents
        .document(DocumentKind::Settings)
        .unwrap_or(Value::Null);
    let actions = config
        .get("tracker")
        .and_then(|tracker| tracker.get("actions"))
        .cloned()
        .unwrap_or(Value::Null);
    let repository_settings = json!({ "actions": actions });
    Ok(LoadContext::from_documents(
        &settings,
        &[&repository_settings],
        &[],
    ))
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
    /// A config that does not split into its documents through the homes.
    #[error("{} does not split into its documents: {source}", path.display())]
    Split {
        /// The config.
        path: PathBuf,
        /// Why.
        #[source]
        source: HomeError,
    },
    /// A settings directory that holds neither `settings.yaml` nor `config.yaml`.
    #[error("{} holds neither settings.yaml nor config.yaml", dir.display())]
    NoSettings {
        /// The directory.
        dir: PathBuf,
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

/// The files of a walk: each relative `/` path to the lowercase hex sha256 of its bytes, and to
/// the bytes.
type Walked = (BTreeMap<String, String>, BTreeMap<String, Vec<u8>>);

/// Every regular file under `root`, its relative `/` path to the lowercase hex sha256 of its
/// bytes, and to its bytes. The walk follows no symbolic link, skips every entry named `.git`,
/// and skips every directory below the root that holds a `.git` entry: a nested repository or a
/// worktree.
fn walk(root: &Path) -> Result<Walked, PipelinesReadError> {
    let mut listing = BTreeMap::new();
    let mut contents = BTreeMap::new();
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for (name, path, is_dir) in entries(&dir)? {
            let relative = format!("{prefix}{name}");
            if !is_dir {
                let bytes = fs::read(&path).map_err(io(&path))?;
                listing.insert(relative.clone(), sha256_hex(&bytes));
                contents.insert(relative, bytes);
            } else if fs::symlink_metadata(path.join(GIT)).is_err() {
                pending.push((path, format!("{relative}/")));
            }
        }
    }
    Ok((listing, contents))
}

fn read_yaml(path: &Path) -> Result<Value, PipelinesReadError> {
    let text = fs::read_to_string(path).map_err(io(path))?;
    yaml(path, &text)
}

/// `text`, the content of `path`, as YAML.
fn yaml(path: &Path, text: &str) -> Result<Value, PipelinesReadError> {
    parse_yaml(text).map_err(|source| PipelinesReadError::Yaml {
        path: path.to_owned(),
        source,
    })
}

/// Reads a definitions directory: its listing, each file with the sha256 of its bytes, each
/// file's bytes, and each file of its document set ([`document_set`]).
pub fn read_definitions(dir: &Path) -> Result<DocumentSet, PipelinesReadError> {
    let (listing, contents) = walk(dir)?;
    let documents = document_set(&listing)
        .into_iter()
        .map(|path| Ok((path.clone(), read_yaml(&dir.join(&path))?)))
        .collect::<Result<_, PipelinesReadError>>()?;
    Ok(DocumentSet {
        documents,
        listing,
        contents,
    })
}

/// Reads the ceiling of the definitions directory `dir`, its `ceiling.yaml`, for the loader's
/// context:
///
/// - an absent file is the open ceiling;
/// - a path that is not a plain file, a symbolic link included, is refused, so that it never
///   reads as absent;
/// - YAML that is no ceiling document, a file without content included, is refused with why.
///
/// # Errors
///
/// A file that cannot be read or is not YAML.
pub fn read_ceiling(dir: &Path) -> Result<ContextCeiling, PipelinesReadError> {
    let path = dir.join(DocumentKind::Ceiling.template());
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(ContextCeiling::default()),
        Err(error) => return Err(io(&path)(error)),
        Ok(metadata) if !metadata.is_file() => {
            return Ok(ContextCeiling::Refused("it is not a plain file".to_owned()));
        }
        Ok(_) => {}
    }
    // Blank lines and comments hold no YAML document, which the parser refuses; here they are the
    // null document, so that a ceiling that lost its content is a refused ceiling.
    let text = fs::read_to_string(&path).map_err(io(&path))?;
    let blank = |line: &str| line.trim().is_empty() || line.trim_start().starts_with('#');
    let document = if text.lines().all(blank) {
        Value::Null
    } else {
        yaml(&path, &text)?
    };
    Ok(match Ceiling::load(Some(document)) {
        Ok(ceiling) => ContextCeiling::Read(ceiling),
        Err(error) => ContextCeiling::Refused(error.to_string()),
    })
}

/// Reads every pipeline pack under `dir`, laid out as `<dir>/<owner>/<pack>/`: its `pack.yaml`,
/// its listing, each file with the sha256 of its bytes, each file's bytes, and each document its
/// `documents` lists that is in the listing and ends in `.yaml`. The loader reports the other
/// listed documents.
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
            let (listing, contents) = walk(&pack_dir)?;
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
                contents,
            });
        }
    }
    Ok(packs)
}
