//! The trees of one work item's root: which repositories the item's kind and components reach,
//! read from the repository files of the project config, and a root with one tree for each,
//! every tree filled in the root's temporary sibling before the root is renamed into place.
//!
//! A design or plan item gets a tree for every repository whose repository file declares one of
//! its components; an implementation item gets the tree of its one repository, and one whose
//! components span repositories is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use mintswarm_config::ProjectConfig;
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::tracker::IssueType;

use super::super::snapshot::remove_tree;
use super::super::{GitError, GitStore, Snapshots};
use super::clone::clone_file;
use super::{CloneMode, DefinitionsSource, WorkName, WorkRoot};

/// Why an item's components give no set of repositories.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ItemReposError {
    /// The item names no component.
    #[error("the item names no component")]
    NoComponents,
    /// A component that no repository file declares: the first in the item's order.
    #[error("no repository declares the component `{name}`")]
    UnknownComponent {
        /// The component's name.
        name: String,
    },
    /// An implementation item whose components belong to more than one repository.
    #[error(
        "the implementation item's components span the repositories {}",
        keys(repos)
    )]
    SpansRepositories {
        /// Every repository its components reach, in the record's order.
        repos: Vec<RepoKey>,
    },
}

/// `repos` as `a, b`.
fn keys(repos: &[RepoKey]) -> String {
    repos
        .iter()
        .map(RepoKey::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The repositories whose trees a work root for an item of `kind` with `components` holds, each
/// once and in the record's repository order, as `config`'s repository files declare them.
///
/// A component's repository is the one whose `repositories/<repo-key>.yaml` lists it under
/// `components`, never a repository's view, which holds every repository's components. The map is
/// well defined because [`load_project_config`](mintswarm_config::load_project_config) refuses a
/// component name two repository files declare, with
/// [`ProjectConfigError::DuplicateComponent`](mintswarm_config::ProjectConfigError::DuplicateComponent)
/// (its step 5).
///
/// A design or plan item keeps every repository found; an implementation item must reach exactly
/// one. An item with no components, or with a component no repository file declares, is refused.
pub fn item_repos(
    kind: IssueType,
    components: &[String],
    config: &ProjectConfig,
) -> Result<Vec<RepoKey>, ItemReposError> {
    if components.is_empty() {
        return Err(ItemReposError::NoComponents);
    }
    let mut owner: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, (_, document)) in config.repositories().iter().enumerate() {
        for name in document.typed().components.iter().flat_map(BTreeMap::keys) {
            owner.insert(name, index);
        }
    }
    let mut reached = BTreeSet::new();
    for name in components {
        let Some(index) = owner.get(name.as_str()) else {
            return Err(ItemReposError::UnknownComponent { name: name.clone() });
        };
        reached.insert(*index);
    }
    let repos: Vec<RepoKey> = reached
        .into_iter()
        .map(|index| config.repositories()[index].0.clone())
        .collect();
    match kind {
        IssueType::Design | IssueType::Plan => Ok(repos),
        IssueType::Implementation if repos.len() == 1 => Ok(repos),
        IssueType::Implementation => Err(ItemReposError::SpansRepositories { repos }),
    }
}

/// Where one repository's tree is cloned from: its store, its snapshot cache and the commit.
#[derive(Clone, Debug)]
pub struct RepoSource<'a> {
    /// The repository's store.
    pub store: &'a GitStore,
    /// The repository's snapshots, `snapshots/<repo-key>/`.
    pub snapshots: &'a Snapshots,
    /// The commit the tree is of.
    pub rev: RevId,
}

/// Why a work root for an item was not made.
#[derive(Debug, thiserror::Error)]
pub enum ItemRootError {
    /// The item's components give no set of repositories.
    #[error(transparent)]
    Repos(#[from] ItemReposError),
    /// A repository the item reaches that the caller gave no source for.
    #[error("no source is given for the repository {0}")]
    NoSource(RepoKey),
    /// Building the root, cloning a tree or renaming the root failed; nothing is left.
    #[error(transparent)]
    Git(#[from] GitError),
    /// Building the root failed, and so did removing its temporary, which is left at `path`.
    #[error("{cause}, and its temporary {} was not removed: {removal}", path.display())]
    NotRemoved {
        /// The failure that stopped the build.
        cause: Box<GitError>,
        /// Why the temporary could not be removed.
        removal: GitError,
        /// The temporary left behind.
        path: PathBuf,
    },
}

impl WorkRoot {
    /// Create the work root `name` under `runner_dir` for an item of `kind` with `components`,
    /// with a tree under `repos/<repo-key>/` for each repository [`item_repos`] gives through
    /// `config`, cloned from that repository's entry in `sources` as
    /// [`WorkRoot::clone_tree`] clones one, and no other tree, and with `definitions/` written
    /// from `definitions` as [`WorkRoot::create`] writes it. Sources for other repositories are
    /// ignored.
    ///
    /// A repository with no source is refused before anything is made, and a refused
    /// `definitions/` before any tree is cloned. Every tree is filled in the root's temporary
    /// sibling, and the root is renamed into place only when all are full, so no root is ever
    /// seen under its final name half filled. A failed clone or rename removes the temporary;
    /// when that removal fails too, [`ItemRootError::NotRemoved`] names the path left.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one input of the root"
    )]
    pub fn create_for_item(
        runner_dir: &Path,
        name: &WorkName,
        kind: IssueType,
        components: &[String],
        config: &ProjectConfig,
        sources: &BTreeMap<RepoKey, RepoSource<'_>>,
        definitions: &DefinitionsSource<'_>,
        mode: CloneMode,
    ) -> Result<WorkRoot, ItemRootError> {
        WorkRoot::create_for_item_with(
            runner_dir,
            name,
            kind,
            components,
            config,
            sources,
            definitions,
            mode,
            clone_file,
        )
    }

    /// [`WorkRoot::create_for_item`] with `clone` as the per-file clone, as
    /// [`WorkRoot::clone_tree_with`] takes one.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one input of the root"
    )]
    pub(crate) fn create_for_item_with<F>(
        runner_dir: &Path,
        name: &WorkName,
        kind: IssueType,
        components: &[String],
        config: &ProjectConfig,
        sources: &BTreeMap<RepoKey, RepoSource<'_>>,
        definitions: &DefinitionsSource<'_>,
        mode: CloneMode,
        clone: F,
    ) -> Result<WorkRoot, ItemRootError>
    where
        F: Fn(&Path, &Path) -> std::io::Result<()>,
    {
        let repos = item_repos(kind, components, config)?;
        let mut chosen = Vec::with_capacity(repos.len());
        for repo in &repos {
            let source = sources
                .get(repo)
                .ok_or_else(|| ItemRootError::NoSource(repo.clone()))?;
            chosen.push((repo, source));
        }
        let staged = WorkRoot::stage(runner_dir, name, &repos, definitions)?;
        let filled = chosen
            .into_iter()
            .try_for_each(|(repo, source)| {
                staged
                    .root
                    .clone_tree_with(
                        source.snapshots,
                        source.store,
                        &source.rev,
                        repo,
                        mode,
                        &clone,
                    )
                    .map(drop)
            })
            .and_then(|()| staged.finish());
        filled.map_err(|cause| {
            let path = staged.root.path();
            match remove_tree(path) {
                Ok(()) => ItemRootError::Git(cause),
                Err(removal) => ItemRootError::NotRemoved {
                    cause: Box::new(cause),
                    removal,
                    path: path.to_owned(),
                },
            }
        })
    }
}
