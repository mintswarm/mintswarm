//! The runner's stores under `repos/`: a store per code repository under its repo key and per
//! other location repository under its derived key, a location on a code repository sharing its
//! store, the clash, owner record and displacement rules, a remote that does not parse, a
//! change branch pushed through a location's store to a local TLS git server, and the code-store
//! record that [`held_code_stores`] lists.
//!
//! Remotes on `github.com` are only parsed, never fetched.

use std::path::{Path, PathBuf};

use mintswarm_config::LocationReader;
use mintswarm_domain::hosting::{GitHost, Host, RepoReadError};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::Location;
use mintswarm_domain::vcs::{BranchName, RepoPath, Token};
use mintswarm_proto::runner::v1::{LocationRole, ProjectLocation, ProjectRepository};
use tempfile::TempDir;

use super::tls::TlsGitServer;
use super::{Fixture, fixture_git, git_probe, text};
use crate::exec::git::{
    BranchPush, CodeStore, GitHostSettings, GitLocationReader, HeldCodeStore, RepoStoreError,
    RepoStores, held_code_stores,
};

/// A code repository keyed `key` at `https://github.com/<repository>.git`.
fn code(key: &str, repository: &str) -> ProjectRepository {
    ProjectRepository {
        repo_key: key.to_owned(),
        remote: format!("https://github.com/{repository}.git"),
        work_branch: "main".to_owned(),
    }
}

/// A location at `remote` on `git_ref`, under `.mintswarm`.
fn location(remote: &str, git_ref: &str) -> ProjectLocation {
    ProjectLocation {
        remote: remote.to_owned(),
        git_ref: git_ref.to_owned(),
        path: ".mintswarm".to_owned(),
    }
}

/// A location at `https://github.com/<repository>.git` on `main`.
fn on_github(repository: &str) -> ProjectLocation {
    location(&format!("https://github.com/{repository}.git"), "main")
}

/// The domain location of `repository` on `git_ref`, under `.mintswarm`.
fn domain(repository: &str, git_ref: &str) -> Location {
    Location {
        host: Host::Github,
        repository: repository.to_owned(),
        git_ref: BranchName(git_ref.to_owned()),
        path: ".mintswarm".to_owned(),
        installation_id: None,
    }
}

/// A runner directory, with the store set and its log.
struct Runner {
    dir: TempDir,
    log: Vec<u8>,
}

impl Runner {
    fn new() -> Runner {
        Runner {
            dir: TempDir::new().unwrap(),
            log: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// [`RepoStores::ensure`] on github.com; the log so far is kept.
    fn ensure(
        &mut self,
        repositories: &[ProjectRepository],
        definitions: Option<&ProjectLocation>,
        settings: Option<&ProjectLocation>,
    ) -> RepoStores {
        self.ensure_on(
            &GitHostSettings::default(),
            repositories,
            definitions,
            settings,
        )
    }

    fn ensure_on(
        &mut self,
        host: &GitHostSettings,
        repositories: &[ProjectRepository],
        definitions: Option<&ProjectLocation>,
        settings: Option<&ProjectLocation>,
    ) -> RepoStores {
        RepoStores::ensure(
            self.dir.path(),
            &git_probe(Some("2.45.0")),
            host,
            repositories,
            definitions,
            settings,
            &mut self.log,
        )
    }

    fn log(&self) -> String {
        String::from_utf8_lossy(&self.log).into_owned()
    }

    /// The names under `repos/`, sorted.
    fn repos(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.path().join("repos"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The store `name` under `repos/`.
    fn store(&self, name: &str) -> PathBuf {
        self.dir.path().join("repos").join(name)
    }

    /// [`held_code_stores`] of the directory; the log so far is kept.
    fn held(&mut self) -> Vec<HeldCodeStore> {
        held_code_stores(self.dir.path(), &git_probe(Some("2.45.0")), &mut self.log)
    }
}

/// The code store keyed `key` at `https://github.com/<repository>.git`, on `main` at `head`, as
/// [`held_code_stores`] lists it.
fn listed(key: &str, repository: &str, head: &str) -> HeldCodeStore {
    HeldCodeStore {
        repo_key: key.parse().unwrap(),
        remote: format!("https://github.com/{repository}.git"),
        work_branch: "main".to_owned(),
        work_branch_head: head.to_owned(),
    }
}

/// The value of `key` in the local config of the store at `path`, or `None` when it is not set.
fn config_key(path: &Path, key: &str) -> Option<String> {
    let output = super::fixture_command(Some(path))
        .args(["config", "--local", "--get", key])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(output.stdout.trim_ascii_end()).into_owned())
}

/// The owner record of the store at `path`.
fn record(path: &Path) -> String {
    text(&fixture_git(
        path,
        &["config", "--local", "--get", "mintswarm.repository"],
    ))
}

/// Every ref of the store at `path` with its object.
fn refs(path: &Path) -> String {
    text(&fixture_git(path, &["for-each-ref"]))
}

/// A commit, under `refname` in the store at `path`.
fn plant_ref(path: &Path, refname: &str) -> String {
    let tree = text(&super::run_fixture(
        super::fixture_command(Some(path)),
        &["mktree"],
        b"",
    ));
    let commit = super::commit_with(path, &tree, &[], b"planted\n", None, 1_795_564_800);
    fixture_git(path, &["update-ref", refname, commit.0.as_str()]);
    commit.0
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

/// A read of `.mintswarm/config.yaml` at `location` through `stores`.
fn read(stores: &RepoStores, location: &Location) -> Result<Option<Vec<u8>>, RepoReadError> {
    let reader = GitLocationReader::through_stores(stores);
    let commit = RevId("0".repeat(40));
    block_on(reader.read(
        location,
        &commit,
        &RepoPath(b".mintswarm/config.yaml".to_vec()),
    ))
}

/// A change branch push of `role` through `stores`, at a commit no store holds.
fn push(stores: &RepoStores, role: LocationRole) -> Result<BranchPush, RepoStoreError> {
    stores.push_change_branch(
        role,
        &BranchName("change/1".to_owned()),
        &RevId("0".repeat(40)),
        None,
        Token::new("unused"),
    )
}

#[test]
fn two_code_repositories_and_a_definitions_location_give_exactly_three_stores() {
    let mut runner = Runner::new();
    let stores = runner.ensure(
        &[
            code("acme--app", "acme/app"),
            code("acme--docs", "acme/docs"),
        ],
        Some(&on_github("tools/Defs")),
        None,
    );
    assert_eq!(
        runner.repos(),
        ["acme--app.git", "acme--docs.git", "tools--defs.git"]
    );
    assert_eq!(
        record(&runner.store("tools--defs.git")),
        "github.com/tools/defs"
    );
    assert_eq!(
        record(&runner.store("acme--app.git")),
        "github.com/acme/app"
    );
    assert_eq!(stores.served_roles(), [LocationRole::Definitions]);
    assert_eq!(
        stores
            .store_for(&domain("tools/defs", "main"))
            .unwrap()
            .path(),
        runner.store("tools--defs.git")
    );
    assert_eq!(
        stores
            .code_stores()
            .iter()
            .map(|store| store.repo_key.to_string())
            .collect::<Vec<_>>(),
        ["acme--app", "acme--docs"]
    );
    assert_eq!(runner.log(), "");
}

#[test]
fn a_location_on_a_code_repository_shares_its_store() {
    let mut runner = Runner::new();
    let settings = location("https://github.com/ACME/App.git", "mintswarm-settings");
    let stores = runner.ensure(&[code("acme--app", "acme/app")], None, Some(&settings));
    assert_eq!(runner.repos(), ["acme--app.git"]);
    assert_eq!(stores.served_roles(), [LocationRole::Settings]);
    assert_eq!(
        stores
            .store_for(&domain("acme/app", "mintswarm-settings"))
            .unwrap()
            .path(),
        runner.store("acme--app.git")
    );
}

#[test]
fn location_repositories_of_one_name_and_two_owners_get_separate_stores() {
    let mut runner = Runner::new();
    let stores = runner.ensure(
        &[],
        Some(&on_github("acme/config")),
        Some(&on_github("other/config")),
    );
    assert_eq!(runner.repos(), ["acme--config.git", "other--config.git"]);
    for (repository, store) in [
        ("acme/config", "acme--config.git"),
        ("other/config", "other--config.git"),
    ] {
        assert_eq!(
            stores
                .store_for(&domain(repository, "main"))
                .unwrap()
                .path(),
            runner.store(store)
        );
    }
}

#[test]
fn a_derived_key_on_a_code_repositorys_repo_key_gives_no_store_and_leaves_the_code_store() {
    let mut runner = Runner::new();
    let repositories = [code("acme--app", "acme/widgets")];
    runner.ensure(&repositories, None, None);
    let store = runner.store("acme--app.git");
    let config = std::fs::read(store.join("config")).unwrap();
    let before = refs(&store);

    let stores = runner.ensure(&repositories, Some(&on_github("ACME/App")), None);
    assert_eq!(runner.repos(), ["acme--app.git"]);
    assert!(stores.served_roles().is_empty());
    let log = runner.log();
    let lines: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("has the store key `acme--app`"))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        lines[0].contains("repo key `acme--app` of the code repository github.com/acme/widgets"),
        "{log}"
    );
    let error = read(&stores, &domain("acme/app", "main")).unwrap_err();
    let RepoReadError::Transport(text) = &error else {
        panic!("{error:?}");
    };
    assert!(
        text.contains("`acme--app`")
            && text.contains("github.com/acme/app")
            && text.contains("github.com/acme/widgets"),
        "{text}"
    );
    assert!(matches!(
        push(&stores, LocationRole::Definitions),
        Err(RepoStoreError::Clash { .. })
    ));
    assert_eq!(std::fs::read(store.join("config")).unwrap(), config);
    assert_eq!(refs(&store), before);
    assert_eq!(record(&store), "github.com/acme/widgets");
}

#[test]
fn a_kept_store_of_a_repository_no_longer_a_code_repository_gives_way_to_a_code_repository() {
    let mut runner = Runner::new();
    let definitions = on_github("acme/app");
    runner.ensure(&[], Some(&definitions), None);
    let store = runner.store("acme--app.git");
    assert_eq!(record(&store), "github.com/acme/app");
    let fetched = plant_ref(&store, "refs/mintswarm/fetched/definitions/heads/main");

    let stores = runner.ensure(
        &[code("acme--app", "acme/widgets")],
        Some(&definitions),
        None,
    );
    let displaced = runner.store("acme--app.git.displaced-1");
    assert_eq!(
        runner.repos(),
        ["acme--app.git", "acme--app.git.displaced-1"]
    );
    assert_eq!(record(&displaced), "github.com/acme/app");
    assert!(refs(&displaced).contains(&fetched));
    let log = runner.log();
    assert!(
        log.lines().any(|line| line.contains("github.com/acme/app")
            && line.contains("github.com/acme/widgets")
            && line.contains(&displaced.display().to_string())),
        "{log}"
    );
    assert_eq!(record(&store), "github.com/acme/widgets");
    assert_eq!(
        stores.code_stores(),
        [CodeStore {
            repo_key: "acme--app".parse().unwrap(),
            repository: "github.com/acme/widgets".to_owned(),
            path: store.clone(),
        }]
    );
    let error = read(&stores, &domain("acme/app", "main")).unwrap_err();
    let RepoReadError::Transport(text) = &error else {
        panic!("{error:?}");
    };
    assert!(text.contains("`acme--app`"), "{text}");
    assert!(matches!(
        push(&stores, LocationRole::Definitions),
        Err(RepoStoreError::Clash { .. })
    ));
}

#[test]
fn a_kept_store_of_a_current_code_repository_is_left_alone() {
    let mut runner = Runner::new();
    runner.ensure(&[code("acme--app", "acme/widgets")], None, None);
    let store = runner.store("acme--app.git");
    let fetched = plant_ref(&store, "refs/mintswarm/fetched/definitions/heads/main");
    let config = std::fs::read(store.join("config")).unwrap();

    let stores = runner.ensure(
        &[
            code("widgets", "acme/widgets"),
            code("acme--app", "acme/other"),
        ],
        None,
        None,
    );
    assert_eq!(runner.repos(), ["acme--app.git", "widgets.git"]);
    assert_eq!(record(&store), "github.com/acme/widgets");
    assert!(refs(&store).contains(&fetched));
    // Only its code-store record is cleared: it is no longer a code store of the answer.
    let without_record = |config: &str| {
        config
            .lines()
            .filter(|line| !line.contains("\tremote = ") && !line.contains("\twork-branch = "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let now = std::fs::read_to_string(store.join("config")).unwrap();
    assert_eq!(
        now.lines().collect::<Vec<_>>().join("\n"),
        without_record(&String::from_utf8(config).unwrap()),
        "only the code-store record changes"
    );
    assert_eq!(config_key(&store, "mintswarm.remote"), None);
    assert_eq!(
        stores.code_stores(),
        [CodeStore {
            repo_key: "widgets".parse().unwrap(),
            repository: "github.com/acme/widgets".to_owned(),
            path: runner.store("widgets.git"),
        }]
    );
    let log = runner.log();
    assert!(
        log.lines()
            .any(|line| line.contains("github.com/acme/widgets")
                && line.contains("github.com/acme/other")),
        "{log}"
    );
}

#[test]
fn a_location_whose_remote_does_not_parse_gets_no_store_and_names_its_remote() {
    let mut runner = Runner::new();
    let remote = "https://elsewhere.example/acme/s.git";
    let stores = runner.ensure(&[], None, Some(&location(remote, "main")));
    assert!(!runner.path().join("repos").exists() || runner.repos().is_empty());
    assert!(
        runner
            .log()
            .lines()
            .any(|line| line.contains("settings") && line.contains(remote)),
        "{}",
        runner.log()
    );
    let error = read(&stores, &domain("acme/s", "main")).unwrap_err();
    let RepoReadError::Transport(text) = &error else {
        panic!("{error:?}");
    };
    assert!(text.contains("settings") && text.contains(remote), "{text}");
    assert!(matches!(
        push(&stores, LocationRole::Settings),
        Err(RepoStoreError::Unresolved { .. })
    ));
    // A location no answer names is outside every store.
    assert_eq!(
        read(&stores, &domain("acme/s", "other")),
        Err(RepoReadError::OutOfRepository)
    );
}

#[test]
fn a_change_branch_reaches_the_locations_remote_through_its_store() {
    let fixture = Fixture::new();
    let server = TlsGitServer::start(&fixture.source, "acme/defs");
    let host = GitHostSettings {
        host: GitHost::parse(&server.host()).unwrap(),
        ca_file: Some(server.root()),
    };
    let mut runner = Runner::new();
    let definitions = location(&server.url("acme/defs"), "main");
    let stores = runner.ensure_on(&host, &[], Some(&definitions), None);
    assert_eq!(runner.repos(), ["acme--defs.git"]);
    let fetched = stores
        .fetch(LocationRole::Definitions, Token::new("unused"))
        .unwrap();
    assert_eq!(fetched, fixture.main);
    let branch = BranchName("change/1".to_owned());
    let pushed = stores
        .push_change_branch(
            LocationRole::Definitions,
            &branch,
            &fetched,
            None,
            Token::new("unused"),
        )
        .unwrap();
    assert_eq!(pushed, BranchPush::Pushed(fetched.clone()));
    assert_eq!(
        text(&fixture_git(
            &fixture.source,
            &["rev-parse", "refs/heads/change/1"]
        )),
        fetched.0
    );
}

#[test]
fn ensure_records_each_code_stores_remote_and_work_branch_and_held_code_stores_lists_only_them() {
    let mut runner = Runner::new();
    runner.ensure(
        &[code("app", "o/app"), code("docs", "o/docs")],
        Some(&on_github("o/app")),
        Some(&on_github("o/settings")),
    );
    assert_eq!(runner.repos(), ["app.git", "docs.git", "o--settings.git"]);
    for name in ["app.git", "docs.git"] {
        assert_eq!(
            config_key(&runner.store(name), "mintswarm.work-branch").as_deref(),
            Some("main")
        );
    }
    assert_eq!(
        config_key(&runner.store("app.git"), "mintswarm.remote").as_deref(),
        Some("https://github.com/o/app.git")
    );
    let settings = runner.store("o--settings.git");
    assert_eq!(config_key(&settings, "mintswarm.remote"), None);
    assert_eq!(config_key(&settings, "mintswarm.work-branch"), None);
    assert_eq!(
        runner.held(),
        [listed("app", "o/app", ""), listed("docs", "o/docs", "")]
    );
    assert_eq!(runner.log(), "");
}

#[test]
fn a_store_no_longer_a_code_store_loses_its_record_and_is_not_listed() {
    let mut runner = Runner::new();
    runner.ensure(&[code("app", "o/app"), code("docs", "o/docs")], None, None);
    let docs = runner.store("docs.git");
    assert!(config_key(&docs, "mintswarm.remote").is_some());

    runner.ensure(&[code("app", "o/app")], None, None);
    assert_eq!(runner.repos(), ["app.git", "docs.git"]);
    assert_eq!(config_key(&docs, "mintswarm.remote"), None);
    assert_eq!(config_key(&docs, "mintswarm.work-branch"), None);
    assert_eq!(record(&docs), "github.com/o/docs");
    assert_eq!(runner.held(), [listed("app", "o/app", "")]);
    let log = runner.log();
    assert!(
        log.lines()
            .any(|line| line.contains("no longer a code store")
                && line.contains(&docs.display().to_string())),
        "{log}"
    );
}

#[test]
fn a_store_left_alone_under_another_key_loses_its_record() {
    let mut runner = Runner::new();
    runner.ensure(&[code("acme--app", "acme/widgets")], None, None);
    let store = runner.store("acme--app.git");

    runner.ensure(
        &[
            code("widgets", "acme/widgets"),
            code("acme--app", "acme/other"),
        ],
        None,
        None,
    );
    assert_eq!(record(&store), "github.com/acme/widgets");
    assert_eq!(config_key(&store, "mintswarm.remote"), None);
    assert_eq!(runner.held(), [listed("widgets", "acme/widgets", "")]);
}

#[test]
fn the_work_branch_head_is_the_stores_work_branch_ref_or_empty() {
    let mut runner = Runner::new();
    runner.ensure(&[code("app", "o/app"), code("docs", "o/docs")], None, None);
    let head = plant_ref(&runner.store("app.git"), "refs/heads/main");
    plant_ref(&runner.store("docs.git"), "refs/heads/other");
    assert_eq!(
        runner.held(),
        [listed("app", "o/app", &head), listed("docs", "o/docs", "")]
    );
}

#[test]
fn a_directory_without_repos_or_with_only_displaced_stores_lists_none() {
    let mut runner = Runner::new();
    // No git runs without `repos/`, so a probe no store opens with lists none all the same.
    let unusable = mintswarm_proto::runner::v1::ProbeResult::default();
    assert_eq!(
        held_code_stores(runner.dir.path(), &unusable, &mut runner.log),
        []
    );

    runner.ensure(&[code("app", "o/app")], None, None);
    std::fs::rename(runner.store("app.git"), runner.store("app.git.displaced-1")).unwrap();
    assert_eq!(runner.held(), []);
    assert_eq!(runner.log(), "");
}
