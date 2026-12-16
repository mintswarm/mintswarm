//! The git location reader on scratch repositories: it refuses a location outside the tree of
//! its repository before any store read, reads an in-tree path at a commit, and serves the
//! project config loader, whose view of a transitional `config.yaml` is that file's config.

use std::path::Path;

use mintswarm_config::{
    CONFIG_FILE, LocationReader, Pins, load_project_config, load_project_setup, load_repo_config,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use tempfile::TempDir;

use super::super::{GitLocationReader, GitStore};
use super::{SETUP_LOCATION, fixture_command, run_fixture, setup_yaml, text, write_setup};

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
      limits: { files: 10, lines: 500, new_files: 3 }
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
