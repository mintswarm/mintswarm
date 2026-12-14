//! `shape_kept` on real repositories: a clean rebase onto a moved work branch and a clean merge
//! of it keep the shape; a rebase that resolves a conflict and a new commit change it; a
//! conflicted merge of the work branch reads as kept, the literal range-diff's blind spot; and an
//! old head with no merge base or a commit the store lacks reads as changed.

use std::path::Path;
use std::process::Command;

use mintswarm_domain::ids::RevId;
use tempfile::TempDir;

use super::{fixture_command, run_fixture, text};
use crate::exec::git::GitStore;

/// A repository with a work tree: `master` holds `base`, and `feature` two commits on it.
struct Repo {
    dir: TempDir,
}

impl Repo {
    fn new() -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
        };
        repo.git(&["init", "--quiet", "--initial-branch=master"]);
        repo.write("a.txt", "one\ntwo\nthree\n");
        repo.write("b.txt", "first\nsecond\n");
        repo.commit("base");
        repo.git(&["checkout", "--quiet", "-b", "feature"]);
        repo.write("b.txt", "first\nsecond from the feature\n");
        repo.commit("feature one");
        repo.write("d.txt", "feature file\n");
        repo.commit("feature two");
        repo
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn command(&self) -> Command {
        let mut command = fixture_command(None);
        command.current_dir(self.path()).env("GIT_EDITOR", "true");
        command
    }

    fn git(&self, args: &[&str]) -> String {
        text(&run_fixture(self.command(), args, b""))
    }

    /// Runs git with `args`, which may fail, and returns whether it succeeded.
    fn try_git(&self, args: &[&str]) -> bool {
        let mut command = self.command();
        command.args(args);
        command.output().unwrap().status.success()
    }

    fn write(&self, name: &str, body: &str) {
        std::fs::write(self.path().join(name), body).unwrap();
    }

    fn commit(&self, message: &str) -> RevId {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "-m", message]);
        self.head()
    }

    fn head(&self) -> RevId {
        self.rev("HEAD")
    }

    fn rev(&self, name: &str) -> RevId {
        RevId(self.git(&["rev-parse", name]))
    }

    /// Moves `master` on by one commit that changes `file` to `body`, and checks `feature` out
    /// again.
    fn move_master(&self, file: &str, body: &str) -> RevId {
        self.git(&["checkout", "--quiet", "master"]);
        self.write(file, body);
        let tip = self.commit("work branch moves");
        self.git(&["checkout", "--quiet", "feature"]);
        tip
    }

    fn store(&self) -> GitStore {
        GitStore::open_checkout(self.path()).unwrap().store
    }
}

#[test]
fn a_clean_rebase_onto_a_moved_work_branch_keeps_the_shape() {
    let repo = Repo::new();
    let old = repo.head();
    let tip = repo.move_master("a.txt", "one\ntwo\nthree\nfour\n");
    repo.git(&["rebase", "--quiet", "master"]);
    let new = repo.head();
    assert_ne!(old, new);
    assert!(repo.store().shape_kept(&old, &new, &tip));
}

#[test]
fn a_clean_merge_of_the_work_branch_keeps_the_shape() {
    let repo = Repo::new();
    let old = repo.head();
    let tip = repo.move_master("a.txt", "one\ntwo\nthree\nfour\n");
    repo.git(&["merge", "--quiet", "--no-edit", "master"]);
    let new = repo.head();
    assert_ne!(old, new);
    assert!(repo.store().shape_kept(&old, &new, &tip));
}

#[test]
fn a_rebase_that_resolves_a_conflict_changes_the_shape() {
    let repo = Repo::new();
    let old = repo.head();
    let tip = repo.move_master("b.txt", "first\nsecond from the work branch\n");
    assert!(!repo.try_git(&["rebase", "--quiet", "master"]));
    repo.write(
        "b.txt",
        "first\nsecond from the work branch and the feature\n",
    );
    repo.git(&["add", "b.txt"]);
    repo.git(&["rebase", "--continue"]);
    let new = repo.head();
    assert!(!repo.store().shape_kept(&old, &new, &tip));
}

#[test]
fn a_new_commit_changes_the_shape() {
    let repo = Repo::new();
    let old = repo.head();
    repo.write("e.txt", "more\n");
    let new = repo.commit("feature three");
    let tip = repo.rev("master");
    assert!(!repo.store().shape_kept(&old, &new, &tip));
}

/// The literal range-diff leaves merge commits out, so a conflict resolved inside a merge of the
/// work branch reads as kept. Pinned, so that changing it is deliberate.
#[test]
fn a_conflicted_merge_of_the_work_branch_reads_as_kept() {
    let repo = Repo::new();
    let old = repo.head();
    let tip = repo.move_master("b.txt", "first\nsecond from the work branch\n");
    assert!(!repo.try_git(&["merge", "--quiet", "--no-edit", "master"]));
    repo.write(
        "b.txt",
        "first\nsecond from the work branch and the feature\n",
    );
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "--no-edit"]);
    let new = repo.head();
    assert!(repo.store().shape_kept(&old, &new, &tip));
}

#[test]
fn an_old_head_with_no_merge_base_changes_the_shape() {
    let repo = Repo::new();
    let new = repo.head();
    repo.git(&["checkout", "--quiet", "--orphan", "unrelated"]);
    repo.write("other.txt", "other\n");
    let old = repo.commit("unrelated");
    let tip = repo.rev("master");
    assert!(!repo.store().shape_kept(&old, &new, &tip));
}

#[test]
fn a_commit_the_store_lacks_changes_the_shape() {
    let repo = Repo::new();
    let new = repo.head();
    let tip = repo.rev("master");
    let missing = RevId("0123456789abcdef0123456789abcdef01234567".to_owned());
    let store = repo.store();
    assert!(!store.shape_kept(&missing, &new, &tip));
    assert!(!store.shape_kept(&new, &missing, &tip));
}

#[test]
fn the_same_head_keeps_the_shape() {
    let repo = Repo::new();
    let head = repo.head();
    let tip = repo.rev("master");
    assert!(repo.store().shape_kept(&head, &head, &tip));
}
