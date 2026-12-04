//! The project record and the checkout's repository, for the tools that read project config at
//! a commit of their own checkout: `tool field`, `tool commit` and the floor tools (`tool
//! plan-floor`, `tool plan-decision`, `tool decomposition-floor` and `tool landing-floor`), which
//! take the path of the config's source document from it ([`config_source`]).
//! The `base-config` step of ship and address takes its source document from [`single_source`].
//!
//! The record comes from the setup file ([`SETUP_FILE`]) in the checkout, through
//! [`load_project_setup`] and [`ProjectDraft::into_record`](mintswarm_domain::project::ProjectDraft::into_record).
//! The checkout's repository is the code repository whose work branch holds the definitions
//! location in tree; a record whose definitions are out of tree is refused, since the git
//! location reader serves in-tree locations only. Both locations are read at the one commit the
//! tool reads at ([`pins`]).

use std::fmt;
use std::path::Path;

use mintswarm_config::{
    CONFIG_FILE, DocumentSource, Pins, ProjectConfig, ProjectConfigError, RepoView, SETUP_FILE,
    load_project_config, load_project_setup,
};
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::{CodeRepository, ProjectRecord};

use super::tracker::runtime;
use crate::exec::git::{GitLocationReader, GitStore};

/// Why the record could not be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SetupError {
    /// The checkout holds no setup file.
    Missing,
    /// The setup file cannot be read, or does not describe a project record.
    Unusable(String),
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(f, "the checkout holds no {SETUP_FILE}"),
            Self::Unusable(message) => f.write_str(message),
        }
    }
}

/// The project record of the setup file in the checkout whose work tree's top is `top`.
pub(crate) fn record(top: &Path) -> Result<ProjectRecord, SetupError> {
    let path = top.join(SETUP_FILE);
    let text = match std::fs::read(&path) {
        Ok(bytes) => String::from_utf8(bytes)
            .map_err(|_| SetupError::Unusable(format!("{SETUP_FILE} is not UTF-8")))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(SetupError::Missing);
        }
        Err(error) => {
            return Err(SetupError::Unusable(format!(
                "cannot read {SETUP_FILE}: {error}"
            )));
        }
    };
    load_project_setup(&text)
        .map_err(|error| SetupError::Unusable(format!("{SETUP_FILE}: {error}")))?
        .into_record()
        .map_err(|error| SetupError::Unusable(format!("{SETUP_FILE}: {error}")))
}

/// The code repository of `record` whose work branch holds the definitions location in tree:
/// the checkout's. Refused, naming the definitions location, when the definitions are out of
/// tree.
pub(crate) fn checkout_repository(record: &ProjectRecord) -> Result<&CodeRepository, String> {
    let definitions = record.definitions();
    record
        .repositories()
        .iter()
        .find(|repository| {
            repository.host == definitions.host
                && repository
                    .repository
                    .eq_ignore_ascii_case(&definitions.repository)
                && repository.setup.work_branch == definitions.git_ref
        })
        .ok_or_else(|| {
            format!(
                "the definitions location ({} at {}, path {:?}) is not in the tree of a code \
                 repository's work branch, which this tool reads",
                definitions.repository, definitions.git_ref.0, definitions.path
            )
        })
}

/// Both pins at `commit`.
pub(crate) fn pins(commit: &RevId) -> Pins {
    Pins {
        definitions: commit.clone(),
        settings: commit.clone(),
    }
}

/// Why a blocking load failed.
#[derive(Debug)]
pub(crate) enum LoadError {
    /// No runtime, or the checkout's repository could not be found.
    Setup(String),
    /// The loader refused the project config.
    Config(ProjectConfigError),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Setup(message) => f.write_str(message),
            Self::Config(error) => write!(f, "{error}"),
        }
    }
}

/// `record`'s project config at `commit` of the checkout's repository in `store`, loaded on a
/// runtime of its own; never call it where a runtime is running. It passes no slug-to-role
/// pairs: the runner has none, and no runner tool reads the actions, so actions that name an App
/// slug in a transitional `config.yaml` stay unmapped without failing the load.
pub(crate) fn load_blocking(
    store: &GitStore,
    record: &ProjectRecord,
    commit: &RevId,
) -> Result<ProjectConfig, LoadError> {
    let repository = checkout_repository(record).map_err(LoadError::Setup)?;
    let reader = GitLocationReader::new(store, repository);
    let runtime = runtime().map_err(LoadError::Setup)?;
    runtime
        .block_on(load_project_config(&reader, record, &pins(commit), None))
        .map_err(LoadError::Config)
}

/// The path of the repository config's source document at `commit` of the checkout whose work
/// tree's top is `top`, read through `store`: the one distinct source of the checkout
/// repository's view, which the floors read and their records name.
///
/// When the project config does not load, the path is the definitions location's
/// [`CONFIG_FILE`], so a floor words a config that does not load itself. Refused, as its message:
/// a setup file that is missing or unusable, a checkout repository that cannot be found or no
/// runtime, a project config with no view of the checkout's repository, and a view built from
/// several distinct source documents, naming each.
pub(crate) fn config_source(
    top: &Path,
    store: &GitStore,
    commit: &RevId,
) -> Result<String, String> {
    let record = record(top).map_err(|error| error.to_string())?;
    let config = match load_blocking(store, &record, commit) {
        Ok(config) => config,
        Err(LoadError::Setup(message)) => return Err(message),
        Err(LoadError::Config(_)) => return Ok(fallback(&record.definitions().path)),
    };
    let repository = checkout_repository(&record)?;
    view_source(config.view(&repository.repo_key), &repository.repo_key)
}

/// The path of the one distinct source of `view`, the view of the repository `key`; refused, as
/// `tool commit` words it, when the project config has no view of it.
fn view_source(view: Option<&RepoView>, key: &RepoKey) -> Result<String, String> {
    let view = view.ok_or_else(|| format!("the project config has no view of {key}"))?;
    single_source(view.sources())
}

/// The definitions location's [`CONFIG_FILE`], under its `path`: the file alone at the root.
fn fallback(path: &str) -> String {
    if path.is_empty() {
        CONFIG_FILE.to_owned()
    } else {
        format!("{path}/{CONFIG_FILE}")
    }
}

/// The path of the one distinct source among `sources`, the same path with the same sha256 in
/// each; refused, naming every distinct path in order, when there are several or none.
pub(crate) fn single_source(sources: &[DocumentSource]) -> Result<String, String> {
    let mut distinct: Vec<&DocumentSource> = Vec::new();
    for source in sources {
        if !distinct
            .iter()
            .any(|seen| seen.path == source.path && seen.sha256 == source.sha256)
        {
            distinct.push(source);
        }
    }
    match distinct.as_slice() {
        [one] => Ok(String::from_utf8_lossy(&one.path.0).into_owned()),
        _ => {
            let paths: Vec<String> = distinct
                .iter()
                .map(|source| String::from_utf8_lossy(&source.path.0).into_owned())
                .collect();
            Err(format!(
                "the repository config is built from {} source documents ({}), and one is \
                 required",
                distinct.len(),
                paths.join(", ")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_config::LocationKind;
    use mintswarm_domain::hosting::Host;
    use mintswarm_domain::project::Location;
    use mintswarm_domain::vcs::{BranchName, RepoPath};

    use super::*;

    fn source(path: &str, sha256: &str) -> DocumentSource {
        DocumentSource {
            name: "config.yaml".to_owned(),
            kind: LocationKind::Definitions,
            location: Location {
                host: Host::Github,
                repository: "owner/name".to_owned(),
                git_ref: BranchName("master".to_owned()),
                path: "factory".to_owned(),
                installation_id: None,
            },
            path: RepoPath(path.as_bytes().to_vec()),
            commit: RevId("0".repeat(40)),
            sha256: sha256.to_owned(),
        }
    }

    #[test]
    fn one_source_gives_its_path() {
        let sources = [source("factory/config.yaml", "a")];
        assert_eq!(
            single_source(&sources).as_deref(),
            Ok("factory/config.yaml")
        );
    }

    #[test]
    fn the_same_source_repeated_is_one_source() {
        let sources = [
            source("factory/config.yaml", "a"),
            source("factory/config.yaml", "a"),
            source("factory/config.yaml", "a"),
        ];
        assert_eq!(
            single_source(&sources).as_deref(),
            Ok("factory/config.yaml")
        );
    }

    #[test]
    fn several_distinct_sources_are_refused_naming_each() {
        let sources = [
            source("factory/definitions.yaml", "a"),
            source("factory/settings.yaml", "b"),
            source("factory/definitions.yaml", "a"),
        ];
        let message = single_source(&sources).unwrap_err();
        assert!(message.contains("factory/definitions.yaml, factory/settings.yaml"));
    }

    #[test]
    fn the_same_path_with_other_bytes_is_another_source() {
        let sources = [
            source("factory/config.yaml", "a"),
            source("factory/config.yaml", "b"),
        ];
        assert!(single_source(&sources).is_err());
    }

    #[test]
    fn no_source_is_refused() {
        assert!(single_source(&[]).is_err());
    }

    #[test]
    fn a_missing_view_is_refused() {
        let key = RepoKey::new("acme--widgets").expect("a repo key");
        assert!(view_source(None, &key).is_err());
    }

    #[test]
    fn the_fallback_is_the_definitions_config_file() {
        assert_eq!(fallback(".mintswarm"), ".mintswarm/config.yaml");
        assert_eq!(fallback(""), "config.yaml");
    }
}
