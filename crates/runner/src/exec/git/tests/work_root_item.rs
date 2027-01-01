//! Work roots for an item: the repositories its kind and components reach, read from the
//! repository files of a three-repository project config, a tree for each and no other, the
//! refusals, a root that appears only when every tree is full, its `definitions/` written before
//! any tree is cloned, and its removal.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use mintswarm_config::{Pins, ProjectConfig, load_project_config, load_project_setup};
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::tracker::IssueType;
use mintswarm_domain::vcs::Vcs;

use super::super::{
    CloneMode, DefinitionsSource, GitError, GitStore, ItemReposError, ItemRootError, RepoSource,
    Snapshots, WorkName, WorkRoot, item_repos, snapshots_path,
};
use super::{Fixture, MemoryReader, SETUP_LOCATION, block_on};

/// A project with the code repositories `a`, `b` and `c`, one tracker on `o/a`, and both
/// locations at [`SETUP_LOCATION`] of `o/a`.
const SETUP: &str = "project: fixture
repositories:
  - { repo_key: a, repo: o/a, work_branch: main }
  - { repo_key: b, repo: o/b, work_branch: main }
  - { repo_key: c, repo: o/c, work_branch: main }
trackers:
  - { tracker_key: issues, repo: o/a }
locations:
  definitions: { repo: o/a, ref: main, path: .mintswarm }
  settings: { repo: o/a, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: o/a, branch: mintswarm-memories }
decision_tracker: issues
";

/// `settings.yaml` with the review caps the config requires.
const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";

/// The repository files: `a` declares `runner` and `docs`, `b` declares `ui`, `c` declares `api`.
const REPOSITORIES: [(&str, &[&str]); 3] =
    [("a", &["runner", "docs"]), ("b", &["ui"]), ("c", &["api"])];

fn key(name: &str) -> RepoKey {
    RepoKey::new(name).unwrap()
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn keys(names: &[&str]) -> Vec<RepoKey> {
    names.iter().map(|name| key(name)).collect()
}

/// The project config of [`SETUP`], loaded through the shared in-memory reader.
fn config() -> ProjectConfig {
    let record = load_project_setup(SETUP).unwrap().into_record().unwrap();
    let mut files = vec![
        (
            format!("{SETUP_LOCATION}/definitions.yaml"),
            "{}\n".to_owned(),
        ),
        (
            format!("{SETUP_LOCATION}/settings.yaml"),
            SETTINGS.to_owned(),
        ),
        (
            format!("{SETUP_LOCATION}/mappings/default.yaml"),
            "kinds:\n  source: labels\n".to_owned(),
        ),
    ];
    for (repo, components) in REPOSITORIES {
        let mut text = "components:\n".to_owned();
        for component in components {
            text.push_str(&format!(
                "  {component}:\n    paths: [\"{component}/**\"]\n"
            ));
        }
        files.push((format!("{SETUP_LOCATION}/repositories/{repo}.yaml"), text));
    }
    let reader = MemoryReader(
        files
            .into_iter()
            .map(|(path, text)| (path, text.into_bytes()))
            .collect(),
    );
    let commit = RevId("1111111111111111111111111111111111111111".to_owned());
    let pins = Pins {
        definitions: commit.clone(),
        settings: commit,
    };
    block_on(load_project_config(&reader, &record, &pins, None)).unwrap()
}

/// Three fixture stores keyed `a`, `b` and `c`, each with its own commit and snapshots, and the
/// project config that names them; the roots' definitions are `dir` of the fixture's `side` in
/// store `a`.
struct World {
    fx: Fixture,
    runner: PathBuf,
    config: ProjectConfig,
    repos: Vec<(RepoKey, GitStore, Snapshots, RevId)>,
}

impl World {
    fn new() -> World {
        let fx = Fixture::new();
        let runner = fx.dir.path().join("state");
        let revs = [fx.main.clone(), fx.base.clone(), fx.orphan.clone()];
        let repos = ["a", "b", "c"]
            .into_iter()
            .zip(revs)
            .map(|(name, rev)| {
                let repo = key(name);
                let store = fx.fetched_store(name);
                let snapshots = Snapshots::open(&snapshots_path(&runner, &repo)).unwrap();
                (repo, store, snapshots, rev)
            })
            .collect();
        World {
            fx,
            runner,
            config: config(),
            repos,
        }
    }

    /// A source for every repository.
    fn sources(&self) -> BTreeMap<RepoKey, RepoSource<'_>> {
        self.repos
            .iter()
            .map(|(repo, store, snapshots, rev)| {
                (
                    repo.clone(),
                    RepoSource {
                        store,
                        snapshots,
                        rev: rev.clone(),
                    },
                )
            })
            .collect()
    }

    /// The definitions of every root: `dir` of the fixture's `side`, read through store `a`.
    fn definitions(&self) -> DefinitionsSource<'_> {
        DefinitionsSource {
            store: &self.repos[0].1,
            rev: self.fx.side.clone(),
            path: "dir".to_owned(),
        }
    }

    fn create(
        &self,
        name: &str,
        kind: IssueType,
        components: &[&str],
        sources: &BTreeMap<RepoKey, RepoSource<'_>>,
    ) -> Result<WorkRoot, ItemRootError> {
        WorkRoot::create_for_item(
            &self.runner,
            &WorkName::new(name).unwrap(),
            kind,
            &names(components),
            &self.config,
            sources,
            &self.definitions(),
            CloneMode::CopyOnly,
        )
    }

    /// The names under `worktrees/`.
    fn worktrees(&self) -> Vec<String> {
        listing(&self.runner.join(crate::exec::store::WORKTREES_DIR))
    }

    /// Check that `root`'s tree of `name` holds the files of that repository's commit.
    fn holds_its_commit(&self, root: &WorkRoot, name: &str) {
        let (repo, store, _, rev) = self
            .repos
            .iter()
            .find(|(repo, ..)| repo.as_str() == name)
            .unwrap();
        holds(&root.repo(repo), store, rev);
    }
}

/// The names in `dir`, sorted; none when it is missing.
fn listing(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Check that every regular file of `rev` is in `tree` with the commit's bytes.
fn holds(tree: &Path, store: &GitStore, rev: &RevId) {
    let mut files = 0;
    for entry in store.list_tree(rev).unwrap() {
        if entry.mode & 0o170_000 != 0o100_000 {
            continue;
        }
        let path = tree.join(OsStr::from_bytes(&entry.path.0));
        let data = store.read_blob(rev, &entry.path).unwrap().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data, "{}", path.display());
        files += 1;
    }
    assert!(files > 0);
}

#[test]
fn a_design_or_plan_item_gets_a_tree_for_each_repository_its_components_touch() {
    let world = World::new();
    let sources = world.sources();
    for (kind, name) in [(IssueType::Design, "design"), (IssueType::Plan, "plan")] {
        assert_eq!(
            item_repos(kind, &names(&["runner", "ui"]), &world.config),
            Ok(keys(&["a", "b"]))
        );
        let root = world
            .create(name, kind, &["runner", "ui"], &sources)
            .unwrap();
        assert_eq!(
            root.path(),
            WorkRoot::path_in(&world.runner, &WorkName::new(name).unwrap())
        );
        assert_eq!(listing(&root.path().join("repos")), ["a", "b"]);
        world.holds_its_commit(&root, "a");
        world.holds_its_commit(&root, "b");
        assert_eq!(listing(&root.definitions()), ["deep.txt", "nested.txt"]);
    }
}

#[test]
fn an_implementation_item_gets_the_tree_of_its_one_repository_only() {
    let world = World::new();
    assert_eq!(
        item_repos(
            IssueType::Implementation,
            &names(&["runner", "docs"]),
            &world.config
        ),
        Ok(keys(&["a"]))
    );
    let root = world
        .create(
            "work",
            IssueType::Implementation,
            &["runner", "docs"],
            &world.sources(),
        )
        .unwrap();
    assert_eq!(listing(&root.path().join("repos")), ["a"]);
    world.holds_its_commit(&root, "a");
}

#[test]
fn an_implementation_item_spanning_repositories_is_refused_and_leaves_nothing() {
    let world = World::new();
    let spans = ItemReposError::SpansRepositories {
        repos: keys(&["a", "b"]),
    };
    assert_eq!(
        item_repos(
            IssueType::Implementation,
            &names(&["ui", "runner"]),
            &world.config
        ),
        Err(spans.clone())
    );
    let error = world
        .create(
            "work",
            IssueType::Implementation,
            &["runner", "ui"],
            &world.sources(),
        )
        .unwrap_err();
    assert!(matches!(error, ItemRootError::Repos(found) if found == spans));
    assert!(!world.worktrees().contains(&"work".to_owned()));
}

#[test]
fn no_components_and_an_unknown_component_are_refused() {
    let world = World::new();
    assert_eq!(
        item_repos(IssueType::Design, &[], &world.config),
        Err(ItemReposError::NoComponents)
    );
    let unknown = ItemReposError::UnknownComponent {
        name: "nowhere".to_owned(),
    };
    assert_eq!(
        item_repos(
            IssueType::Plan,
            &names(&["runner", "nowhere", "elsewhere"]),
            &world.config
        ),
        Err(unknown.clone())
    );
    let sources = world.sources();
    let error = world
        .create("empty", IssueType::Design, &[], &sources)
        .unwrap_err();
    assert!(matches!(
        error,
        ItemRootError::Repos(ItemReposError::NoComponents)
    ));
    let error = world
        .create("unknown", IssueType::Plan, &["runner", "nowhere"], &sources)
        .unwrap_err();
    assert!(matches!(error, ItemRootError::Repos(found) if found == unknown));
    assert!(world.worktrees().is_empty());
}

#[test]
fn a_repository_with_no_source_is_refused_before_anything_is_made() {
    let world = World::new();
    let mut sources = world.sources();
    sources.remove(&key("b"));
    let error = world
        .create("work", IssueType::Design, &["runner", "ui"], &sources)
        .unwrap_err();
    assert!(matches!(error, ItemRootError::NoSource(repo) if repo == key("b")));
    assert!(world.worktrees().is_empty());
}

#[test]
fn a_failed_clone_leaves_neither_the_root_nor_its_temporary() {
    let world = World::new();
    let mut sources = world.sources();
    let missing = RevId("0123456789abcdef0123456789abcdef01234567".to_owned());
    sources.get_mut(&key("b")).unwrap().rev = missing;
    let error = world
        .create("work", IssueType::Design, &["runner", "ui"], &sources)
        .unwrap_err();
    assert!(matches!(error, ItemRootError::Git(_)), "{error:?}");
    assert_eq!(world.worktrees(), Vec::<String>::new());
    let root = world
        .create(
            "work",
            IssueType::Design,
            &["runner", "ui"],
            &world.sources(),
        )
        .unwrap();
    world.holds_its_commit(&root, "a");
    world.holds_its_commit(&root, "b");
}

#[test]
fn the_root_appears_only_when_every_tree_is_full() {
    let world = World::new();
    let name = WorkName::new("work").unwrap();
    let final_path = WorkRoot::path_in(&world.runner, &name);
    let fail_in = |repo: Option<&'static str>| {
        let seen = Cell::new(false);
        let definitions_first = Cell::new(true);
        let clones = Cell::new(0_usize);
        let result = WorkRoot::create_for_item_with(
            &world.runner,
            &name,
            IssueType::Design,
            &names(&["runner", "ui"]),
            &world.config,
            &world.sources(),
            &world.definitions(),
            CloneMode::Auto,
            |_: &Path, dest: &Path| {
                clones.set(clones.get() + 1);
                seen.set(seen.get() || std::fs::symlink_metadata(&final_path).is_ok());
                let text = dest.to_string_lossy();
                let staged = Path::new(&text[..text.find("/repos/").unwrap()]);
                definitions_first.set(
                    definitions_first.get() && staged.join("definitions/deep.txt").is_file(),
                );
                let in_failing = repo.is_some_and(|repo| {
                    dest.to_string_lossy().contains(&format!("/repos/{repo}/"))
                });
                if in_failing {
                    Err(std::io::ErrorKind::PermissionDenied.into())
                } else {
                    // Refused, so the walk copies the file.
                    Err(std::io::ErrorKind::Unsupported.into())
                }
            },
        );
        assert!(clones.get() > 0);
        assert!(
            definitions_first.get(),
            "a tree was cloned before definitions/ was written"
        );
        (result, seen.get())
    };

    let (result, seen) = fail_in(Some("b"));
    assert!(matches!(
        result,
        Err(ItemRootError::Git(GitError::Io { .. }))
    ));
    assert!(
        !seen,
        "the root appeared under its final name before its trees were full"
    );
    assert!(
        world.worktrees().is_empty(),
        "a failed build leaves neither definitions/ nor a temporary"
    );

    let (result, seen) = fail_in(None);
    let root = result.unwrap();
    assert!(
        !seen,
        "the root appeared under its final name before its trees were full"
    );
    assert_eq!(root.path(), final_path);
    assert_eq!(world.worktrees(), ["work"]);
    world.holds_its_commit(&root, "a");
    world.holds_its_commit(&root, "b");
    assert_eq!(listing(&root.definitions()), ["deep.txt", "nested.txt"]);
}

#[test]
fn a_missing_definitions_commit_refuses_the_root_before_any_tree_is_cloned() {
    let world = World::new();
    let definitions = DefinitionsSource {
        rev: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        ..world.definitions()
    };
    let clones = Cell::new(0_usize);
    let error = WorkRoot::create_for_item_with(
        &world.runner,
        &WorkName::new("work").unwrap(),
        IssueType::Design,
        &names(&["runner", "ui"]),
        &world.config,
        &world.sources(),
        &definitions,
        CloneMode::Auto,
        |_: &Path, _: &Path| {
            clones.set(clones.get() + 1);
            Err(std::io::ErrorKind::Unsupported.into())
        },
    )
    .unwrap_err();
    assert!(
        matches!(error, ItemRootError::Git(GitError::NotFound(_))),
        "{error:?}"
    );
    assert_eq!(clones.get(), 0, "a tree was cloned");
    assert!(world.worktrees().is_empty());
}

#[test]
fn removing_the_root_removes_every_tree_it_holds() {
    let world = World::new();
    let sources = world.sources();
    let root = world
        .create("work", IssueType::Design, &["runner", "ui"], &sources)
        .unwrap();
    let sibling = world
        .create("sibling", IssueType::Design, &["runner", "ui"], &sources)
        .unwrap();
    for repo in keys(&["a", "b"]) {
        let locked = root.repo(&repo).join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("file"), b"x\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    WorkRoot::remove(&world.runner, &WorkName::new("work").unwrap()).unwrap();
    assert!(std::fs::symlink_metadata(root.path()).is_err());
    assert_eq!(world.worktrees(), ["sibling"]);
    assert_eq!(listing(&sibling.path().join("repos")), ["a", "b"]);
    world.holds_its_commit(&sibling, "a");
    world.holds_its_commit(&sibling, "b");
}
