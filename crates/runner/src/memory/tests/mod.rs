//! Tests of the memory store's clone and of recall: a fixture store repository built with git
//! plumbing on a `memory` branch, which moves and merges pushed branches, a seeded `FakePlane` in
//! development mode that names it as the project's memory store through a test-only `file://`
//! remote, a session with it, and a clone under a temporary runner directory.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test.

mod recall;
mod store;

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::memory::{Created, Memory, Provenance, Scope};
use mintswarm_proto::fakes::plane::{FakePlane, RunningFakePlane};
use mintswarm_proto::runner::v1::{MemoryStoreLocation, ProjectRepository};
use mintswarm_rules::memory::{path_for, slug_from_title, write};
use tempfile::TempDir;

use super::store::{StoreClone, StoredMemory};
use crate::daemon::session::{Backoff, Session, SessionConfig};
use crate::exec::git::GitHostSettings;
use crate::exec::git::tests::{fixture_command, git_probe, run_fixture, text};

/// The longest any wait lasts before the test fails as hung.
pub(crate) const BOUND: Duration = Duration::from_secs(20);

/// The text every fake credential token starts with.
pub(crate) const TOKEN_TEXT: &str = "fake-credential-";

/// The memory store's branch.
pub(crate) const BRANCH: &str = "memory";

/// A log the test reads back.
#[derive(Clone, Default)]
pub(crate) struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A memory of `scope` titled `title` with the body `body`, and no optional field.
pub(crate) fn memory(title: &str, scope: Scope, body: &str) -> Memory {
    Memory {
        title: title.to_owned(),
        applies_when: None,
        scope,
        paths: Vec::new(),
        evidence: None,
        provenance: Provenance::Session,
        created: Created::parse("2026-12-07T10:00:00Z").unwrap(),
        body: body.to_owned(),
    }
}

/// A stored memory at `path`, as a read gives it, without git.
pub(super) fn stored(path: &str, memory: Memory) -> StoredMemory {
    let text = write(&memory);
    StoredMemory {
        path: path.to_owned(),
        sha256: crate::corpus::stored::sha256_hex(&text),
        text,
        memory,
    }
}

/// The fixture store repository: a bare repository whose `memory` branch is built commit by
/// commit from a temporary index.
pub(crate) struct Source {
    /// Kept so the repository lives as long as the fixture.
    _dir: TempDir,
    git_dir: PathBuf,
    index: PathBuf,
    head: Option<RevId>,
    time: u64,
}

impl Source {
    pub(crate) fn new() -> Source {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let git_dir = root.join("source.git");
        run_fixture(
            fixture_command(None),
            &[
                OsStr::new("init"),
                OsStr::new("--bare"),
                OsStr::new("--quiet"),
                git_dir.as_os_str(),
            ],
            b"",
        );
        Source {
            index: root.join("index"),
            _dir: dir,
            git_dir,
            head: None,
            time: 1_765_000_000,
        }
    }

    /// The source's bare repository.
    pub(crate) fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// The source as a `file://` URL.
    pub(crate) fn url(&self) -> String {
        format!("file://{}", self.git_dir.display())
    }

    /// Fixture git on the source, with the fixture's index; its trimmed output.
    pub(crate) fn git(&self, args: &[&str], stdin: &[u8]) -> String {
        let mut command = fixture_command(Some(&self.git_dir));
        command.env("GIT_INDEX_FILE", &self.index);
        text(&run_fixture(command, args, stdin))
    }

    /// Stages `bytes` at `path` with the git mode `mode`.
    pub(super) fn add(&self, path: &str, mode: &str, bytes: &[u8]) {
        let blob = self.git(&["hash-object", "-w", "--stdin"], bytes);
        let info = format!("{mode},{blob},{path}");
        self.git(&["update-index", "--add", "--cacheinfo", &info], b"");
    }

    /// Stages `memory` at its scope's path, named by its title's slug; returns the path and the
    /// file's text.
    pub(crate) fn add_memory(&self, memory: &Memory) -> (String, String) {
        let path = path_for(&memory.scope, &slug_from_title(&memory.title));
        let text = write(memory);
        self.add(&path, "100644", text.as_bytes());
        (path, text)
    }

    /// Commits the staged tree on `memory` and returns the commit.
    pub(crate) fn commit(&mut self) -> RevId {
        let tree = self.git(&["write-tree"], b"");
        self.time += 60;
        let date = format!("{} +0000", self.time);
        let mut command = fixture_command(Some(&self.git_dir));
        command
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date);
        let mut args = vec!["commit-tree".to_owned(), tree];
        if let Some(parent) = &self.head {
            args.extend(["-p".to_owned(), parent.0.clone()]);
        }
        let commit = text(&run_fixture(command, &args, b"a commit\n"));
        self.git(
            &["update-ref", &format!("refs/heads/{BRANCH}"), &commit],
            b"",
        );
        self.head = Some(RevId(commit.clone()));
        RevId(commit)
    }

    /// Merges the pushed branch `branch` into `memory` with a merge commit at the fixture's next
    /// date, makes the merged tree the staged one, and returns the merge.
    pub(crate) fn merge(&mut self, branch: &str) -> RevId {
        let head = self.head().expect("the store branch has a commit");
        let theirs = self.git(&["rev-parse", &format!("refs/heads/{branch}")], b"");
        let tree = self.git(&["merge-tree", "--write-tree", &head.0, &theirs], b"");
        let tree = tree.lines().next().unwrap_or_default().to_owned();
        self.git(&["read-tree", &tree], b"");
        self.time += 60;
        let date = format!("{} +0000", self.time);
        let mut command = fixture_command(Some(&self.git_dir));
        command
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date);
        let args = ["commit-tree", &tree, "-p", &head.0, "-p", &theirs];
        let commit = text(&run_fixture(
            command,
            &args,
            format!("Merge {branch}\n").as_bytes(),
        ));
        self.git(
            &["update-ref", &format!("refs/heads/{BRANCH}"), &commit],
            b"",
        );
        self.head = Some(RevId(commit.clone()));
        RevId(commit)
    }

    /// The source's branches, by their names under `refs/heads/`, sorted.
    pub(crate) fn branches(&self) -> Vec<String> {
        let out = self.git(
            &[
                "for-each-ref",
                "--format=%(refname:lstrip=2)",
                "refs/heads/",
            ],
            b"",
        );
        let mut branches: Vec<String> = out.lines().map(str::to_owned).collect();
        branches.sort();
        branches
    }

    /// The commit the store branch `memory` is at, if it has one.
    pub(crate) fn head(&self) -> Option<RevId> {
        self.head.clone()
    }
}

/// A started `FakePlane` in development mode, whose memory store is `memory_store` when given.
pub(crate) async fn plane(memory_store: Option<String>) -> RunningFakePlane {
    let mut plane = FakePlane::new(
        "acme",
        [ProjectRepository {
            repo_key: "app".to_owned(),
            remote: "git@github.com:o/app.git".to_owned(),
            work_branch: "main".to_owned(),
        }],
    )
    .development();
    if let Some(remote) = memory_store {
        plane = plane.memory_store(MemoryStoreLocation {
            remote,
            branch: BRANCH.to_owned(),
        });
    }
    plane.start().await.unwrap()
}

/// A session with the plane at `url`, with a backoff of tens of milliseconds, logging to `log`.
pub(crate) fn session(url: &str, log: &Log) -> Session {
    let mut config = SessionConfig::new(url);
    config.backoff = Backoff::new(Duration::from_millis(20), Duration::from_millis(100));
    Session::spawn(config, log.clone())
}

/// A session with `plane`, connected within the bound.
pub(crate) async fn connected(plane: &RunningFakePlane, log: &Log) -> Session {
    let session = session(plane.url(), log);
    tokio::time::timeout(BOUND, session.wait_connected())
        .await
        .expect("the session connects within the bound")
        .expect("the session connects");
    session
}

/// A clone under a fresh runner directory, allowed the test-only `file://` remote, logging to
/// `log`; the runner directory is the returned path.
pub(crate) fn clone_in(log: &Log) -> (TempDir, PathBuf, StoreClone) {
    let tmp = TempDir::new().unwrap();
    let runner = tmp.path().canonicalize().unwrap().join("runner");
    let mut clone = StoreClone::open(
        &runner,
        &git_probe(Some("2.45.0")),
        &GitHostSettings::default(),
        log.clone(),
    )
    .unwrap();
    clone.git_mut().allow_file_remote();
    (tmp, runner, clone)
}

/// Writes an executable shell script at `path`.
pub(crate) fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
