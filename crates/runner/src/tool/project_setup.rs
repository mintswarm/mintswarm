//! The project record and the checkout's repository, for the tools that read project config at
//! a commit of their own checkout: `tool field` and `tool commit`.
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
    Pins, ProjectConfig, ProjectConfigError, SETUP_FILE, load_project_config, load_project_setup,
};
use mintswarm_domain::ids::RevId;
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
