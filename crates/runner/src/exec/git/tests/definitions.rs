//! The pinned definitions at `definitions/` in a work root, end to end: a location on a code
//! repository read through the shared code store into a root built for an implementation item,
//! and a location in a separate repository read through its location store into a root with no
//! code repository, both fetched from a local TLS git server. Each root's `definitions/` holds
//! exactly the location's files at the commit, relative to the location's path, and cannot be
//! written; it is a sibling of `repos/`, never inside a tree.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use mintswarm_config::{Pins, ProjectConfig, load_project_config, load_project_setup};
use mintswarm_domain::hosting::{GitHost, Host};
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::Location;
use mintswarm_domain::tracker::IssueType;
use mintswarm_domain::vcs::{BranchName, Token, Vcs};
use mintswarm_proto::runner::v1::{LocationRole, ProjectLocation, ProjectRepository};
use tempfile::TempDir;

use super::super::{
    CloneMode, DefinitionsSource, GitError, GitHostSettings, GitStore, RepoSource, RepoStores,
    Snapshots, WorkName, WorkRoot, snapshots_path,
};
use super::tls::TlsGitServer;
use super::work_root_item::SETTINGS;
use super::{
    MemoryReader, SETUP_LOCATION, block_on, commit_with, fixture_command, fixture_git, git_probe,
    run_fixture, setup_yaml, text,
};

/// A bare repository at `dir` with `files`, each `(mode, path, bytes)`, committed on `branch`;
/// the commit.
fn repository(dir: &Path, branch: &str, files: &[(&str, &str, &[u8])]) -> RevId {
    run_fixture(
        fixture_command(None),
        &["init", "--bare", "--quiet", dir.to_str().unwrap()],
        b"",
    );
    let index = dir.with_extension("index");
    let indexed = || {
        let mut command = fixture_command(Some(dir));
        command.env("GIT_INDEX_FILE", &index);
        command
    };
    for (mode, path, data) in files {
        let blob = text(&run_fixture(
            fixture_command(Some(dir)),
            &["hash-object", "-w", "--stdin"],
            data,
        ));
        run_fixture(
            indexed(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{blob},{path}"),
            ],
            b"",
        );
    }
    let tree = text(&run_fixture(indexed(), &["write-tree"], b""));
    let commit = commit_with(dir, &tree, &[], b"definitions\n", None, 1_795_564_800);
    fixture_git(
        dir,
        &["update-ref", &format!("refs/heads/{branch}"), &commit.0],
    );
    commit
}

/// The store settings that reach `server`.
fn host(server: &TlsGitServer) -> GitHostSettings {
    GitHostSettings {
        host: GitHost::parse(&server.host()).unwrap(),
        ca_file: Some(server.root()),
    }
}

/// The domain location of `repository` on `git_ref` at `path`.
fn domain(repository: &str, git_ref: &str, path: &str) -> Location {
    Location {
        host: Host::Github,
        repository: repository.to_owned(),
        git_ref: BranchName(git_ref.to_owned()),
        path: path.to_owned(),
        installation_id: None,
    }
}

/// The project config of one repository, `acme--app`, whose repository file declares `runner`.
fn config() -> ProjectConfig {
    let record = load_project_setup(&setup_yaml("acme/app", "main"))
        .unwrap()
        .into_record()
        .unwrap();
    let files = [
        ("definitions.yaml", "{}\n"),
        ("settings.yaml", SETTINGS),
        ("mappings/default.yaml", "kinds:\n  source: labels\n"),
        (
            "repositories/acme--app.yaml",
            "components:\n  runner:\n    paths: [\"src/**\"]\n",
        ),
    ];
    let reader = MemoryReader(
        files
            .into_iter()
            .map(|(path, body)| (format!("{SETUP_LOCATION}/{path}"), body.as_bytes().to_vec()))
            .collect(),
    );
    let commit = RevId("1111111111111111111111111111111111111111".to_owned());
    let pins = Pins {
        definitions: commit.clone(),
        settings: commit,
    };
    block_on(load_project_config(&reader, &record, &pins, None)).unwrap()
}

/// Every entry under `root`, by its path relative to it: a directory's mode, or a file's mode
/// and bytes. A symlink fails the walk.
fn walk(root: &Path) -> BTreeMap<Vec<u8>, (u32, Option<Vec<u8>>)> {
    let mut out = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(root.join(&relative)).unwrap() {
            let entry = entry.unwrap();
            let path = relative.join(entry.file_name());
            let full = root.join(&path);
            let meta = std::fs::symlink_metadata(&full).unwrap();
            assert!(!meta.file_type().is_symlink(), "a symlink at {full:?}");
            let mode = meta.permissions().mode() & 0o7777;
            let data = if meta.is_dir() {
                pending.push(path.clone());
                None
            } else {
                Some(std::fs::read(&full).unwrap())
            };
            out.insert(path.as_os_str().as_bytes().to_vec(), (mode, data));
        }
    }
    out
}

/// Whether `result` failed because the path cannot be written.
fn denied<T: std::fmt::Debug>(result: std::io::Result<T>) -> bool {
    matches!(&result, Err(error) if error.kind() == ErrorKind::PermissionDenied)
}

/// Check that `root`'s `definitions/` holds exactly the entries under `location` of `rev` in
/// `store`, `config.yaml` and `pipelines/run.sh` relative to it, read-only, and that it is a
/// sibling of `repos/` at the root's top level.
fn definitions_are_the_location_files_read_only(
    root: &WorkRoot,
    store: &GitStore,
    rev: &RevId,
    location: &str,
) {
    let definitions = root.definitions();
    assert_eq!(definitions, root.path().join("definitions"));
    let top: Vec<String> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(
        top,
        [
            "definitions",
            "harness",
            "inputs",
            "outputs",
            "repos",
            "scratch",
            "tools"
        ]
    );

    let prefix = if location.is_empty() {
        Vec::new()
    } else {
        format!("{location}/").into_bytes()
    };
    let mut expected = BTreeMap::new();
    for entry in store.list_tree(rev).unwrap() {
        let Some(rest) = entry.path.0.strip_prefix(prefix.as_slice()) else {
            continue;
        };
        for (index, _) in rest.iter().enumerate().filter(|(_, byte)| **byte == b'/') {
            expected.insert(rest[..index].to_vec(), (0o555, None));
        }
        let mode = if entry.mode & 0o111 != 0 {
            0o555
        } else {
            0o444
        };
        let data = store.read_blob(rev, &entry.path).unwrap().unwrap();
        expected.insert(rest.to_vec(), (mode, Some(data)));
    }
    assert_eq!(
        walk(&definitions),
        expected,
        "nothing more and nothing less"
    );
    let names: Vec<&[u8]> = expected.keys().map(Vec::as_slice).collect();
    assert_eq!(
        names,
        [&b"config.yaml"[..], b"pipelines", b"pipelines/run.sh"]
    );
    let mode = |path: &Path| {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(mode(&definitions), 0o555);
    assert_eq!(mode(&definitions.join("config.yaml")), 0o444);
    assert_eq!(mode(&definitions.join("pipelines")), 0o555);
    assert_eq!(mode(&definitions.join("pipelines/run.sh")), 0o555);

    if rustix::process::geteuid().is_root() {
        println!("running as root, so the write attempts under definitions/ are skipped");
        return;
    }
    let create = |path: &Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(path)
    };
    assert!(denied(create(&definitions.join("new.txt"))));
    assert!(denied(create(&definitions.join("pipelines/new.txt"))));
    assert!(denied(
        std::fs::OpenOptions::new()
            .write(true)
            .open(definitions.join("config.yaml"))
    ));
    assert!(denied(std::fs::create_dir(definitions.join("new"))));
    assert!(!definitions.join("new.txt").exists());
    assert!(!definitions.join("pipelines/new.txt").exists());
    assert!(!definitions.join("new").exists());
}

#[test]
fn definitions_in_a_code_repository_are_the_location_files_read_only() {
    let remote = TempDir::new().unwrap();
    let bare = remote.path().join("app.git");
    let commit = repository(
        &bare,
        "main",
        &[
            ("100644", ".mintswarm/config.yaml", b"kind: definitions\n"),
            ("100755", ".mintswarm/pipelines/run.sh", b"#!/bin/sh\n"),
            ("100644", "src/lib.rs", b"pub fn lib() {}\n"),
        ],
    );
    let server = TlsGitServer::start(&bare, "acme/app");
    let runner = TempDir::new().unwrap();
    let definitions = ProjectLocation {
        remote: server.url("acme/app"),
        git_ref: "main".to_owned(),
        path: ".mintswarm".to_owned(),
    };
    let repository = ProjectRepository {
        repo_key: "acme--app".to_owned(),
        remote: server.url("acme/app"),
        work_branch: "main".to_owned(),
    };
    let mut log = Vec::new();
    let stores = RepoStores::ensure(
        runner.path(),
        &git_probe(Some("2.45.0")),
        &host(&server),
        &[repository],
        Some(&definitions),
        None,
        &mut log,
    );
    let fetched = stores
        .fetch(LocationRole::Definitions, Token::new("unused"))
        .unwrap();
    assert_eq!(fetched, commit);

    let location = domain("acme/app", "main", ".mintswarm");
    let source = DefinitionsSource::through_stores(&stores, &location, commit.clone()).unwrap();
    assert_eq!(
        source.store.path(),
        runner.path().join("repos/acme--app.git"),
        "the location shares the code store"
    );
    assert_eq!(source.path, ".mintswarm");

    let key = RepoKey::new("acme--app").unwrap();
    let snapshots = Snapshots::open(&snapshots_path(runner.path(), &key)).unwrap();
    let sources = BTreeMap::from([(
        key.clone(),
        RepoSource {
            store: source.store,
            snapshots: &snapshots,
            rev: commit.clone(),
        },
    )]);
    let root = WorkRoot::create_for_item(
        runner.path(),
        &WorkName::new("work").unwrap(),
        IssueType::Implementation,
        &["runner".to_owned()],
        &config(),
        &sources,
        &source,
        CloneMode::CopyOnly,
    )
    .unwrap();
    definitions_are_the_location_files_read_only(&root, source.store, &commit, ".mintswarm");

    // The cloned tree holds the location's files where the commit has them, and no
    // `definitions` entry at any depth.
    let tree = root.repo(&key);
    assert_eq!(
        std::fs::read(tree.join(".mintswarm/config.yaml")).unwrap(),
        b"kind: definitions\n"
    );
    assert_eq!(
        std::fs::read(tree.join("src/lib.rs")).unwrap(),
        b"pub fn lib() {}\n"
    );
    for path in walk(&tree).keys() {
        let name = Path::new(OsStr::from_bytes(path)).file_name().unwrap();
        assert_ne!(name, "definitions", "{path:?}");
    }
    assert_eq!(
        root.definitions().parent(),
        root.path().join("repos").parent()
    );
}

#[test]
fn definitions_in_a_separate_repository_are_the_location_files_read_only() {
    let remote = TempDir::new().unwrap();
    let bare = remote.path().join("defs.git");
    let commit = repository(
        &bare,
        "mintswarm-definitions",
        &[
            ("100644", "config.yaml", b"kind: definitions\n"),
            ("100755", "pipelines/run.sh", b"#!/bin/sh\n"),
        ],
    );
    let server = TlsGitServer::start(&bare, "acme/defs");
    let runner = TempDir::new().unwrap();
    let definitions = ProjectLocation {
        remote: server.url("acme/defs"),
        git_ref: "mintswarm-definitions".to_owned(),
        path: String::new(),
    };
    let mut log = Vec::new();
    let stores = RepoStores::ensure(
        runner.path(),
        &git_probe(Some("2.45.0")),
        &host(&server),
        &[],
        Some(&definitions),
        None,
        &mut log,
    );
    let fetched = stores
        .fetch(LocationRole::Definitions, Token::new("unused"))
        .unwrap();
    assert_eq!(fetched, commit);

    let location = domain("acme/defs", "mintswarm-definitions", "");
    let source = DefinitionsSource::through_stores(&stores, &location, commit.clone()).unwrap();
    assert_eq!(
        source.store.path(),
        runner.path().join("repos/acme--defs.git"),
        "the location reads its own store"
    );
    let root =
        WorkRoot::create(runner.path(), &WorkName::new("work").unwrap(), &[], &source).unwrap();
    definitions_are_the_location_files_read_only(&root, source.store, &commit, "");

    // A location path that holds nothing refuses the root and leaves nothing.
    let empty = DefinitionsSource {
        path: "absent".to_owned(),
        ..source.clone()
    };
    let error =
        WorkRoot::create(runner.path(), &WorkName::new("other").unwrap(), &[], &empty).unwrap_err();
    assert!(
        matches!(&error, GitError::EmptyLocation { path, .. } if path == "absent"),
        "{error:?}"
    );
    let left: Vec<_> = std::fs::read_dir(runner.path().join("worktrees"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, [OsStr::new("work")]);
}
