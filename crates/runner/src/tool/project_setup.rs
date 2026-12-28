//! The project record and the checkout's repository, for the tools that read project config at
//! a commit of their own checkout: `tool field`, `tool commit` and the floor tools (`tool
//! plan-floor`, `tool plan-decision`, `tool decomposition-floor` and `tool landing-floor`), which
//! take the path of the config's source document from it ([`config_source`]).
//! The `base-config` step of ship and address takes its source document from [`single_source`].
//! `tool pr-labels`, `tool cla check`, `tool ancestor-decisions` and `tool new-packages` take the
//! loaded config, or the definitions location's config file when it does not load, from
//! [`config_at`].
//!
//! The record comes, through [`load_project_setup`] and
//! [`ProjectDraft::into_record`](mintswarm_domain::project::ProjectDraft::into_record), from a
//! setup file at a path the tool is given ([`record_from`]), or from the setup file
//! ([`SETUP_FILE`]) at a commit of the git store ([`record_at`]), never from the checkout's
//! working copy of it, so a job's own changes to it never decide how a tool reads the job: the
//! `base-config` step and `tool commit --work-branch` read it at the work branch, `tool
//! gate-select` and `tool gate-launch` at the merge base, and `tool field`, the fact item's config
//! ([`base_config`](super::fact::item::base_config)), [`config_at`], [`config_source`], `tool
//! landing-facts` and `tool readiness` at the commit they read the config at.
//! The checkout's repository is the code repository whose work branch holds the definitions
//! location in tree; a record whose definitions are out of tree is refused, since the git location
//! reader serves in-tree locations only. Both locations are read at the one commit the tool reads
//! at ([`pins`]), through the git location reader
//! ([`load_blocking`]) or any other ([`load_blocking_with`]), such as the working-tree reader `tool
//! gate-paths` reads through ([`WorkingTreeReader`]).
//!
//! The gate tools take every distinct source path of a view ([`source_paths`]), and word a
//! document a load names with the path it is kept at ([`document_path`]).

mod working_tree;

pub(crate) use working_tree::WorkingTreeReader;

use std::fmt;
use std::path::Path;

use mintswarm_config::{
    CONFIG_FILE, DocumentKind, DocumentSource, LocationKind, LocationReader, Pins, ProjectConfig,
    ProjectConfigError, RepoView, SETUP_FILE, Scope, TrackerMapping, load_project_config,
    load_project_setup, load_tracker_mapping,
};
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::{CodeRepository, Location, ProjectRecord};
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::io_phrase::read_phrase;

use super::tracker::runtime;
use crate::exec::git::{GitLocationReader, GitStore};

/// Why the record could not be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SetupError {
    /// The setup file is not there: not at the given path, or not in the commit's tree.
    Missing,
    /// The setup file cannot be read, or does not describe a project record.
    Unusable(String),
}

impl SetupError {
    /// The message for a record read at `at`, such as `origin/master` ([`record_at`]): `no
    /// <setup file> at <at>` when the file is missing there, and the reader's own otherwise.
    pub(crate) fn at(self, at: &str) -> String {
        match self {
            Self::Missing => format!("no {SETUP_FILE} at {at}"),
            Self::Unusable(message) => message,
        }
    }
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(f, "there is no {SETUP_FILE}"),
            Self::Unusable(message) => f.write_str(message),
        }
    }
}

/// The project record of the setup file at `path`, which messages name as `shown`; a file that
/// is not there is [`SetupError::Missing`], and a file that cannot be read otherwise is worded
/// with [`read_phrase`].
pub(crate) fn record_from(path: &Path, shown: &str) -> Result<ProjectRecord, SetupError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(SetupError::Missing);
        }
        Err(error) => {
            return Err(SetupError::Unusable(format!(
                "cannot read {shown}: {}",
                read_phrase(error.kind())
            )));
        }
    };
    record_of(bytes, shown)
}

/// The project record of the setup file ([`SETUP_FILE`]) at `commit` in `store`, read from the
/// git store as a blob, never from a work tree; messages name it as `SETUP_FILE at <at>`, such as
/// `origin/master`. A commit whose tree has no such file is [`SetupError::Missing`], and a git
/// failure is logged and worded as `the VCS failed`.
pub(crate) fn record_at(
    store: &GitStore,
    commit: &RevId,
    at: &str,
) -> Result<ProjectRecord, SetupError> {
    let bytes = store
        .read_blob(commit, &RepoPath(SETUP_FILE.as_bytes().to_vec()))
        .map_err(|error| {
            tracing::warn!(error = %error, "the VCS failed");
            SetupError::Unusable("the VCS failed".to_owned())
        })?
        .ok_or(SetupError::Missing)?;
    record_of(bytes, &format!("{SETUP_FILE} at {at}"))
}

/// The project record of the setup file's `bytes`, which messages name as `shown`.
fn record_of(bytes: Vec<u8>, shown: &str) -> Result<ProjectRecord, SetupError> {
    let text = String::from_utf8(bytes)
        .map_err(|_| SetupError::Unusable(format!("{shown} is not UTF-8")))?;
    load_project_setup(&text)
        .map_err(|error| SetupError::Unusable(format!("{shown}: {error}")))?
        .into_record()
        .map_err(|error| SetupError::Unusable(format!("{shown}: {error}")))
}

/// The code repository of `record` whose work branch holds the definitions location in tree:
/// the checkout's. Refused, naming the definitions location, when the definitions are out of
/// tree.
pub(crate) fn checkout_repository(record: &ProjectRecord) -> Result<&CodeRepository, String> {
    let definitions = record.definitions();
    record
        .repositories()
        .iter()
        .find(|repository| in_tree(definitions, repository))
        .ok_or_else(|| {
            format!(
                "the definitions location ({} at {}, path {:?}) is not in the tree of a code \
                 repository's work branch, which this tool reads",
                definitions.repository, definitions.git_ref.0, definitions.path
            )
        })
}

/// Whether `location` is in the tree of `repository`: its host and locator, the locator in any
/// ASCII case, on its work branch.
pub(crate) fn in_tree(location: &Location, repository: &CodeRepository) -> bool {
    location.host == repository.host
        && location
            .repository
            .eq_ignore_ascii_case(&repository.repository)
        && location.git_ref == repository.setup.work_branch
}

/// The view `config` gives of the checkout's `repository`; refused, naming the repository, when
/// the project config has none.
pub(crate) fn checkout_view<'c>(
    config: &'c ProjectConfig,
    repository: &CodeRepository,
) -> Result<&'c RepoView, String> {
    config
        .view(&repository.repo_key)
        .ok_or_else(|| format!("the project config has no view of {}", repository.repo_key))
}

/// The typed mapping of the project's tracker on `repo` at `base`, for `tool field` and `tool
/// issue file`: the record from the setup file at `base` in `store`, and the mapping read through
/// the git location reader over the checkout's repository in `store`. Refused, as its message: a
/// setup file or checkout repository that cannot be had, a `repo` that is no tracker's, and a
/// mapping that does not load or type.
pub(crate) async fn tracker_mapping_at(
    store: &GitStore,
    base: &RevId,
    repo: &str,
) -> Result<TrackerMapping, String> {
    let record = record_at(store, base, &base.0).map_err(|error| error.at(&base.0))?;
    let repository = checkout_repository(&record)?;
    let tracker = record
        .trackers()
        .iter()
        .find(|tracker| tracker.locator.eq_ignore_ascii_case(repo))
        .ok_or_else(|| format!("--repo {repo} is the repository of no tracker of the project"))?;
    let reader = GitLocationReader::new(store, repository);
    let mapping = load_tracker_mapping(&reader, &record, &tracker.tracker_key, base)
        .await
        .map_err(|error| format!("the tracker mapping at the base: {error}"))?;
    TrackerMapping::from_document(mapping.typed())
        .map_err(|error| format!("{} at the base: {error}", mapping.source().name))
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
    load_blocking_with(&GitLocationReader::new(store, repository), record, commit)
}

/// `record`'s project config at `commit`, read through `reader` on a runtime of its own, as
/// [`load_blocking`] loads it; never call it where a runtime is running.
pub(crate) fn load_blocking_with(
    reader: &impl LocationReader,
    record: &ProjectRecord,
    commit: &RevId,
) -> Result<ProjectConfig, LoadError> {
    let runtime = runtime().map_err(LoadError::Setup)?;
    runtime
        .block_on(load_project_config(reader, record, &pins(commit), None))
        .map_err(LoadError::Config)
}

/// The distinct paths of `sources`, in the order they first appear.
pub(crate) fn source_paths(sources: &[DocumentSource]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for source in sources {
        let path = String::from_utf8_lossy(&source.path.0).into_owned();
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// The path a document that a [`ProjectConfigError`] names as `document` is shown with: under
/// the settings location's path for a document the homes keep at the settings location, and
/// under the definitions location's path for any other but [`CONFIG_FILE`]. [`CONFIG_FILE`] is
/// under the path both locations share, and bare when their paths differ, since either may hold
/// the failing file.
pub(crate) fn document_path(record: &ProjectRecord, document: &str) -> String {
    let definitions = &record.definitions().path;
    let settings = &record.settings().path;
    if document == CONFIG_FILE {
        if definitions == settings {
            return config_file_under(definitions);
        }
        return CONFIG_FILE.to_owned();
    }
    let at_settings = DocumentKind::ALL
        .iter()
        .any(|kind| kind.location_kind() == LocationKind::Settings && names(*kind, document));
    joined(if at_settings { settings } else { definitions }, document)
}

/// Whether `document` is a name of a document of `kind`: its template, or for a document of
/// one repository or mapping, a name in its directory.
fn names(kind: DocumentKind, document: &str) -> bool {
    let template = kind.template();
    match kind.scope() {
        Scope::Project => document == template,
        Scope::Repository | Scope::Mapping => template
            .split_once('/')
            .is_some_and(|(dir, _)| document.starts_with(&format!("{dir}/"))),
    }
}

/// `name` under the location path `path`: the name alone at the root.
fn joined(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
}

/// The project config at a commit, or what a tool words its refusal from when it does not load.
#[derive(Debug)]
pub(crate) enum ConfigAt {
    /// The project config loaded.
    Loaded {
        /// The project config, boxed since it is far larger than the other variant.
        config: Box<ProjectConfig>,
        /// The checkout's repository, whose view the tool reads.
        repository: CodeRepository,
    },
    /// The loader refused the project config.
    Unloaded {
        /// The path of the definitions location's [`CONFIG_FILE`].
        path: String,
        /// That file's bytes at the commit, `None` when it is not there.
        bytes: Option<Vec<u8>>,
        /// The loader's refusal.
        error: ProjectConfigError,
    },
}

/// The project config at `commit`, read through `store` with the project record of the setup
/// file at `commit` ([`record_at`]), never the work tree's, with the checkout's repository; or,
/// when the loader refuses it, the definitions location's [`CONFIG_FILE`] with its bytes at
/// `commit` and the loader's error, so a tool words a config that does not load as it reads it.
///
/// Refused, as its message: a setup file that is missing or unusable at `commit`, a checkout repository that
/// cannot be found or no runtime, and a failed read of the config file.
pub(crate) fn config_at(store: &GitStore, commit: &RevId) -> Result<ConfigAt, String> {
    let record = record_at(store, commit, &commit.0).map_err(|error| error.at(&commit.0))?;
    match load_blocking(store, &record, commit) {
        Ok(config) => {
            let repository = checkout_repository(&record)?.clone();
            Ok(ConfigAt::Loaded {
                config: Box::new(config),
                repository,
            })
        }
        Err(LoadError::Setup(message)) => Err(message),
        Err(LoadError::Config(error)) => {
            let path = config_file_under(&record.definitions().path);
            let bytes = store
                .read_blob(commit, &RepoPath(path.as_bytes().to_vec()))
                .map_err(|error| {
                    tracing::warn!(error = %error, "the VCS failed");
                    "the VCS failed".to_owned()
                })?;
            Ok(ConfigAt::Unloaded { path, bytes, error })
        }
    }
}

/// The path of the repository config's source document at `commit`, read through `store` with the
/// project record of the setup file at `commit` ([`record_at`]), never the work tree's: the one
/// distinct source of the checkout
/// repository's view, which the floors read and their records name.
///
/// When the project config does not load, the path is the definitions location's
/// [`CONFIG_FILE`], so a floor words a config that does not load itself. Refused, as its message:
/// a setup file that is missing or unusable at `commit`, a checkout repository that cannot be
/// found or no runtime, a project config with no view of the checkout's repository, and a view built from
/// several distinct source documents, naming each.
pub(crate) fn config_source(store: &GitStore, commit: &RevId) -> Result<String, String> {
    let record = record_at(store, commit, &commit.0).map_err(|error| error.at(&commit.0))?;
    let config = match load_blocking(store, &record, commit) {
        Ok(config) => config,
        Err(LoadError::Setup(message)) => return Err(message),
        Err(LoadError::Config(_)) => return Ok(config_file_under(&record.definitions().path)),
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

/// [`CONFIG_FILE`] under the location path `path`, such as the definitions location's: the file
/// alone at the root.
pub(crate) fn config_file_under(path: &str) -> String {
    joined(path, CONFIG_FILE)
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

    fn setup(definitions: &str, settings: &str) -> ProjectRecord {
        let text = format!(
            "project: widgets\n\
             repositories:\n\
             \x20 - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: main }}\n\
             trackers:\n  - {{ tracker_key: acme--widgets, repo: acme/widgets }}\n\
             locations:\n\
             \x20 definitions: {{ repo: acme/widgets, ref: main, path: \"{definitions}\" }}\n\
             \x20 settings: {{ repo: acme/widgets, ref: main, path: \"{settings}\" }}\n\
             memories:\n\
             \x20 {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}\n\
             decision_tracker: acme--widgets\n"
        );
        load_project_setup(&text)
            .expect("the setup file loads")
            .into_record()
            .expect("the setup file is a record")
    }

    #[test]
    fn the_config_file_at_one_shared_path_is_under_it() {
        let record = setup(".mintswarm", ".mintswarm");
        assert_eq!(
            document_path(&record, "config.yaml"),
            ".mintswarm/config.yaml"
        );
    }

    #[test]
    fn the_config_file_at_different_paths_is_bare() {
        let record = setup("factory", "settings");
        assert_eq!(document_path(&record, "config.yaml"), "config.yaml");
    }

    #[test]
    fn a_settings_document_is_under_the_settings_path() {
        let record = setup("factory", "settings");
        assert_eq!(
            document_path(&record, "settings.yaml"),
            "settings/settings.yaml"
        );
        assert_eq!(
            document_path(&record, "mappings/github.yaml"),
            "settings/mappings/github.yaml"
        );
        assert_eq!(
            document_path(&record, "repositories/acme--widgets.yaml"),
            "factory/repositories/acme--widgets.yaml"
        );
        assert_eq!(
            document_path(&record, "definitions.yaml"),
            "factory/definitions.yaml"
        );
    }

    #[test]
    fn source_paths_are_distinct_in_order() {
        let sources = [
            source("factory/definitions.yaml", "a"),
            source("factory/settings.yaml", "b"),
            source("factory/definitions.yaml", "c"),
        ];
        assert_eq!(
            source_paths(&sources),
            ["factory/definitions.yaml", "factory/settings.yaml"]
        );
    }

    #[test]
    fn the_config_file_under_a_path_is_joined_to_it() {
        assert_eq!(config_file_under(".mintswarm"), ".mintswarm/config.yaml");
        assert_eq!(config_file_under(""), "config.yaml");
    }

    /// A config the loader takes, at [`SETUP_LOCATION`](crate::exec::git::tests::SETUP_LOCATION).
    const CONFIG: &str = "tracker:
  kind: github
  kinds:
    source: labels
components:
  runner:
    paths: [\"src/**\"]
pipeline:
  plan:
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

    /// A scratch repository on `master` whose one commit holds the config and, with
    /// `setup_committed`, the setup file for `acme/widgets`; after the commit, its work tree's
    /// setup file holds `worktree_setup`. Its store and the commit.
    fn scratch(dir: &Path, setup_committed: bool, worktree_setup: &str) -> (GitStore, RevId) {
        use crate::exec::git::tests::{fixture_command, run_fixture, text, write_setup};
        let git = |args: &[&str]| {
            let mut command = fixture_command(None);
            command.current_dir(dir);
            text(&run_fixture(command, args, b""))
        };
        git(&["init", "-q", "-b", "master"]);
        let config = dir.join(config_file_under(".mintswarm"));
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, CONFIG).unwrap();
        git(&["add", "--", ".mintswarm/config.yaml"]);
        if setup_committed {
            write_setup(dir, "acme/widgets", "master");
            git(&["add", "--", SETUP_FILE]);
        }
        git(&["commit", "-q", "-m", "base"]);
        std::fs::create_dir_all(dir.join(SETUP_FILE).parent().unwrap()).unwrap();
        std::fs::write(dir.join(SETUP_FILE), worktree_setup).unwrap();
        let checkout = GitStore::open_checkout(dir).unwrap();
        (checkout.store, checkout.head.unwrap())
    }

    #[test]
    fn the_config_at_a_commit_takes_the_setup_file_at_it_not_the_work_trees() {
        use crate::exec::git::tests::setup_yaml;
        let dir = tempfile::TempDir::new().unwrap();
        // a working copy the runner refuses, as a job's that adds a setup key
        let refused = format!("{}unknown_key: 1\n", setup_yaml("acme/widgets", "master"));
        let (store, commit) = scratch(dir.path(), true, &refused);
        assert!(record_from(&dir.path().join(SETUP_FILE), SETUP_FILE).is_err());
        let Ok(ConfigAt::Loaded { repository, .. }) = config_at(&store, &commit) else {
            panic!("the config at the commit loads");
        };
        assert_eq!(repository.repository, "acme/widgets");
        assert_eq!(
            config_source(&store, &commit).as_deref(),
            Ok(".mintswarm/config.yaml")
        );
    }

    #[test]
    fn a_commit_without_the_setup_file_is_refused_whatever_the_work_tree_holds() {
        use crate::exec::git::tests::setup_yaml;
        let dir = tempfile::TempDir::new().unwrap();
        let (store, commit) = scratch(dir.path(), false, &setup_yaml("acme/widgets", "master"));
        assert!(record_from(&dir.path().join(SETUP_FILE), SETUP_FILE).is_ok());
        assert!(config_at(&store, &commit).is_err());
        assert!(config_source(&store, &commit).is_err());
    }
}
