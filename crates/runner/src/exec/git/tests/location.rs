//! The git location reader on scratch repositories: it refuses a location outside the tree of
//! its repository before any store read, reads an in-tree path at a commit, lists a path with the
//! kinds of its entries, and serves the
//! project config loader, whose view of a transitional `config.yaml` is that file's config.
//! Through the runner's stores it reads an out-of-tree location at its own commit, fetched from
//! a local TLS git server, where the checkout reader refuses it.

use std::path::Path;

use mintswarm_config::{
    CONFIG_FILE, LocationReader, Pins, ProjectConfig, ProjectConfigError, load_project_config,
    load_project_setup, load_repo_config,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::{GitHost, Host, RepoReadError};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath, Token};
use mintswarm_proto::runner::v1::{LocationRole, ProjectLocation};
use tempfile::TempDir;

use super::super::{GitHostSettings, GitLocationReader, GitStore, RepoStores};
use super::tls::TlsGitServer;
use super::{
    SETUP_LOCATION, commit_with, fixture_command, fixture_git, git_probe, run_fixture, setup_yaml,
    text, write_setup,
};

/// A config whose view must equal it: `tracker.kind` is the record's and no fixed-name block is
/// empty.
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

/// The config's path from the repository's root.
fn config_path() -> String {
    format!("{SETUP_LOCATION}/{CONFIG_FILE}")
}

/// A scratch repository on `master` with `files` committed and the setup file for
/// `acme/widgets` written in its work tree; its store and the commit.
fn scratch(dir: &Path, files: &[(&str, &str)]) -> (GitStore, RevId) {
    scratch_with(dir, files, &[], &[])
}

/// [`scratch`] with `links` committed too, each a path and the target of the symbolic link there,
/// and a submodule at each path of `submodules`.
fn scratch_with(
    dir: &Path,
    files: &[(&str, &str)],
    links: &[(&str, &str)],
    submodules: &[&str],
) -> (GitStore, RevId) {
    let git = |args: &[&str]| {
        let mut command = fixture_command(None);
        command.current_dir(dir);
        text(&run_fixture(command, args, b""))
    };
    git(&["init", "-q", "-b", "master"]);
    for (path, body) in files {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, body).unwrap();
        git(&["add", "--", path]);
    }
    for (path, target) in links {
        std::os::unix::fs::symlink(target, dir.join(path)).unwrap();
        git(&["add", "--", path]);
    }
    for path in submodules {
        let entry = format!("160000,{},{path}", "4".repeat(40));
        git(&["update-index", "--add", "--cacheinfo", &entry]);
    }
    git(&["commit", "-q", "-m", "base"]);
    write_setup(dir, "acme/widgets", "master");
    let checkout = GitStore::open_checkout(dir).unwrap();
    (checkout.store, checkout.head.unwrap())
}

fn record() -> ProjectRecord {
    load_project_setup(&setup_yaml("acme/widgets", "master"))
        .unwrap()
        .into_record()
        .unwrap()
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

fn read(
    reader: &GitLocationReader<'_>,
    location: &Location,
    commit: &RevId,
    path: &str,
) -> Result<Option<Vec<u8>>, RepoReadError> {
    block_on(reader.read(location, commit, &RepoPath(path.as_bytes().to_vec())))
}

fn list(
    reader: &GitLocationReader<'_>,
    location: &Location,
    commit: &RevId,
    dir: &str,
) -> Result<Listing, RepoReadError> {
    block_on(reader.list(location, commit, &RepoPath(dir.as_bytes().to_vec())))
}

/// The entry of `kind` at `path`.
fn entry(path: &str, kind: EntryKind) -> Entry {
    Entry {
        path: RepoPath(path.as_bytes().to_vec()),
        kind,
    }
}

#[test]
fn a_path_lists_its_files_and_every_other_entry_at_the_commit() {
    let dir = TempDir::new().unwrap();
    let (store, commit) = scratch_with(
        dir.path(),
        &[
            ("permissions/implement/shell/b.yaml", "x"),
            ("permissions/a.yaml", "x"),
            ("permissions-old/c.yaml", "x"),
        ],
        &[
            ("permissions/link.yaml", "a.yaml"),
            ("permissions/review", "implement"),
            ("linked", "permissions"),
        ],
        &["permissions/vendored", "submodule"],
    );
    // A file that is not committed is not at the commit.
    std::fs::write(dir.path().join("permissions/new.yaml"), "x").unwrap();
    let record = record();
    let reader = GitLocationReader::new(&store, &record.repositories()[0]);
    let list = |at: &str| list(&reader, record.definitions(), &commit, at).unwrap();
    let path = |text: &str| RepoPath(text.as_bytes().to_vec());
    let under = [
        path("permissions/a.yaml"),
        path("permissions/implement/shell/b.yaml"),
    ];
    let others = [
        entry("permissions/link.yaml", EntryKind::Link),
        entry("permissions/review", EntryKind::Link),
        entry("permissions/vendored", EntryKind::Submodule),
    ];
    let listing = list("permissions");
    assert_eq!(
        listing.found,
        Some(entry("permissions", EntryKind::Directory))
    );
    assert_eq!(listing.files, under);
    assert_eq!(listing.refused(), others);
    let mut all = vec![path("permissions-old/c.yaml")];
    all.extend(under);
    assert_eq!(list("").files, all);
    assert_eq!(list("absent"), Listing::default());
    // A file, a link and a submodule at the path, and each on the way to it.
    for (at, found, kind) in [
        ("permissions/a.yaml", "permissions/a.yaml", EntryKind::File),
        ("linked", "linked", EntryKind::Link),
        ("linked/shell", "linked", EntryKind::Link),
        ("submodule", "submodule", EntryKind::Submodule),
        ("submodule/shell", "submodule", EntryKind::Submodule),
        (
            "permissions/review/shell",
            "permissions/review",
            EntryKind::Link,
        ),
    ] {
        let listing = list(at);
        assert_eq!(listing.refused(), [entry(found, kind)], "{at}");
        assert!(listing.files.is_empty(), "{at}");
    }
}

#[test]
fn a_location_outside_the_tree_is_refused_before_any_read() {
    let dir = TempDir::new().unwrap();
    let (store, commit) = scratch(dir.path(), &[(&config_path(), CONFIG)]);
    let record = record();
    let reader = GitLocationReader::new(&store, &record.repositories()[0]);

    let mut other_repository = record.definitions().clone();
    other_repository.repository = "acme/gadgets".to_owned();
    let mut other_ref = record.definitions().clone();
    other_ref.git_ref = BranchName("mintswarm-settings".to_owned());
    for location in [other_repository, other_ref] {
        assert_eq!(
            read(&reader, &location, &commit, &config_path()),
            Err(RepoReadError::OutOfRepository),
            "{location:?}"
        );
        assert_eq!(
            list(&reader, &location, &commit, SETUP_LOCATION),
            Err(RepoReadError::OutOfRepository),
            "{location:?}"
        );
    }
}

#[test]
fn an_in_tree_path_gives_its_bytes_and_an_absent_one_none() {
    let dir = TempDir::new().unwrap();
    let (store, commit) = scratch(dir.path(), &[(&config_path(), CONFIG)]);
    let record = record();
    let reader = GitLocationReader::new(&store, &record.repositories()[0]);
    let mut upper = record.definitions().clone();
    upper.repository = "ACME/Widgets".to_owned();
    for location in [record.definitions(), &upper] {
        assert_eq!(
            read(&reader, location, &commit, &config_path()),
            Ok(Some(CONFIG.as_bytes().to_vec()))
        );
        assert_eq!(
            read(&reader, location, &commit, ".mintswarm/absent.yaml"),
            Ok(None)
        );
    }
}

#[test]
fn the_view_through_the_reader_is_the_config_at_the_base() {
    let dir = TempDir::new().unwrap();
    let (store, commit) = scratch(dir.path(), &[(&config_path(), CONFIG)]);
    let record = record();
    let repository = &record.repositories()[0];
    let reader = GitLocationReader::new(&store, repository);
    let pins = Pins {
        definitions: commit.clone(),
        settings: commit.clone(),
    };
    let config = block_on(load_project_config(&reader, &record, &pins, None)).unwrap();
    let view = config.view(&repository.repo_key).unwrap();
    assert_eq!(view.config(), &load_repo_config(CONFIG).unwrap());
    assert_eq!(view.sources().len(), 4);
    for source in view.sources() {
        assert_eq!(source.path, RepoPath(config_path().into_bytes()));
        assert_eq!(source.sha256, sha256_hex(CONFIG.as_bytes()));
        assert_eq!(source.commit, commit);
    }
}

#[test]
fn a_ceiling_that_is_no_plain_file_is_refused_at_every_load() {
    let ceiling = format!("{SETUP_LOCATION}/ceiling.yaml");
    let below = format!("{ceiling}/x");
    let config = config_path();
    let files: &[(&str, &str)] = &[(&config, CONFIG)];
    let with_directory: &[(&str, &str)] = &[(&config, CONFIG), (&below, "x")];
    for (files, links, submodules, kind) in [
        (with_directory, &[][..], &[][..], EntryKind::Directory),
        (files, &[], &[ceiling.as_str()], EntryKind::Submodule),
        (
            files,
            &[(ceiling.as_str(), "config.yaml")],
            &[],
            EntryKind::Link,
        ),
        // A link whose target text is an open ceiling.
        (files, &[(ceiling.as_str(), "{}")], &[], EntryKind::Link),
    ] {
        let dir = TempDir::new().unwrap();
        let (store, commit) = scratch_with(dir.path(), files, links, submodules);
        let error = load(&store, &commit).unwrap_err();
        let ProjectConfigError::NotPlainFile { path, entry, .. } = &error else {
            panic!("{kind}: {error:?}");
        };
        assert_eq!((path, entry.kind), (&ceiling, kind));
    }

    // The location itself a link: it is on the way to the ceiling and the permission tree.
    let dir = TempDir::new().unwrap();
    let files = [("real/config.yaml", CONFIG)];
    let (store, commit) = scratch_with(dir.path(), &files, &[("linked", "real")], &[]);
    let record = record();
    let reader = GitLocationReader::new(&store, &record.repositories()[0]);
    for below in ["linked/ceiling.yaml", "linked/permissions"] {
        let listing = list(&reader, record.definitions(), &commit, below).unwrap();
        assert_eq!(
            listing.refused(),
            [entry("linked", EntryKind::Link)],
            "{below}"
        );
    }
}

/// The project config of `store` at `commit`.
fn load(store: &GitStore, commit: &RevId) -> Result<ProjectConfig, ProjectConfigError> {
    let record = record();
    let reader = GitLocationReader::new(store, &record.repositories()[0]);
    let pins = Pins {
        definitions: commit.clone(),
        settings: commit.clone(),
    };
    block_on(load_project_config(&reader, &record, &pins, None))
}

/// A bare repository at `dir` with `settings.yaml` holding `body` committed on
/// `mintswarm-settings`; the commit.
fn settings_repository(dir: &Path, body: &str) -> RevId {
    run_fixture(
        fixture_command(None),
        &["init", "--bare", "--quiet", dir.to_str().unwrap()],
        b"",
    );
    let blob = text(&run_fixture(
        fixture_command(Some(dir)),
        &["hash-object", "-w", "--stdin"],
        body.as_bytes(),
    ));
    let entry = format!("100644 blob {blob}\tsettings.yaml\n");
    let tree = text(&run_fixture(
        fixture_command(Some(dir)),
        &["mktree"],
        entry.as_bytes(),
    ));
    let commit = commit_with(dir, &tree, &[], b"settings\n", None, 1_795_564_800);
    fixture_git(
        dir,
        &[
            "update-ref",
            "refs/heads/mintswarm-settings",
            commit.0.as_str(),
        ],
    );
    commit
}

#[test]
fn an_out_of_tree_location_is_read_at_its_commit_through_its_store() {
    let remote = TempDir::new().unwrap();
    let bare = remote.path().join("settings.git");
    let commit = settings_repository(&bare, "kind: settings\n");
    let server = TlsGitServer::start(&bare, "acme/settings");
    let host = GitHostSettings {
        host: GitHost::parse(&server.host()).unwrap(),
        ca_file: Some(server.root()),
    };
    let runner = TempDir::new().unwrap();
    let settings = ProjectLocation {
        remote: server.url("acme/settings"),
        git_ref: "mintswarm-settings".to_owned(),
        path: String::new(),
    };
    let mut log = Vec::new();
    let stores = RepoStores::ensure(
        runner.path(),
        &git_probe(Some("2.45.0")),
        &host,
        &[],
        None,
        Some(&settings),
        &mut log,
    );
    let fetched = stores
        .fetch(LocationRole::Settings, Token::new("unused"))
        .unwrap();
    assert_eq!(fetched, commit);
    assert!(runner.path().join("repos/acme--settings.git").is_dir());

    let location = Location {
        host: Host::Github,
        repository: "acme/settings".to_owned(),
        git_ref: BranchName("mintswarm-settings".to_owned()),
        path: String::new(),
        installation_id: None,
    };
    // The checkout reader of the code repository refuses it.
    let dir = TempDir::new().unwrap();
    let (store, _) = scratch(dir.path(), &[(&config_path(), CONFIG)]);
    let record = record();
    let checkout = GitLocationReader::new(&store, &record.repositories()[0]);
    assert_eq!(
        read(&checkout, &location, &commit, "settings.yaml"),
        Err(RepoReadError::OutOfRepository)
    );

    let reader = GitLocationReader::through_stores(&stores);
    assert_eq!(
        read(&reader, &location, &commit, "settings.yaml"),
        Ok(Some(b"kind: settings\n".to_vec()))
    );
    assert_eq!(
        list(&reader, &location, &commit, "").unwrap().files,
        [RepoPath(b"settings.yaml".to_vec())]
    );
}
