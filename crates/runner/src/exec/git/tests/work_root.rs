//! Work roots: their directories, the clone walk, the move and removal.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::vcs::{ChangeKind, ChangeSet, FileChange, TreeMode, Vcs, Workspace};
use rustix::io::Errno;

use super::super::work_root::clone::{clone_file, clone_refused};
use super::super::work_root::move_tree::apply;
use super::super::{
    CloneMode, CloneReport, DefinitionsSource, GitError, GitStore, Snapshots, WorkName, WorkRoot,
    move_tree, snapshots_path,
};
use super::{Fixture, GITLINK, fixture_command, hostile, mktree, run_fixture, text};

/// One entry of a tree on disk, never followed when it is a symlink.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    /// A directory and its mode.
    Dir(u32),
    /// A regular file, its mode and its bytes.
    File(u32, Vec<u8>),
    /// A symlink and its target.
    Link(Vec<u8>),
}

fn mode(meta: &std::fs::Metadata) -> u32 {
    meta.permissions().mode() & 0o7777
}

/// Every entry under `root`, by its path relative to it.
fn walk(root: &Path) -> BTreeMap<Vec<u8>, Node> {
    let mut out = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(root.join(&relative)).unwrap() {
            let entry = entry.unwrap();
            let path = relative.join(entry.file_name());
            let full = root.join(&path);
            let meta = std::fs::symlink_metadata(&full).unwrap();
            let node = if meta.file_type().is_symlink() {
                Node::Link(
                    std::fs::read_link(&full)
                        .unwrap()
                        .as_os_str()
                        .as_bytes()
                        .to_vec(),
                )
            } else if meta.is_dir() {
                pending.push(path.clone());
                Node::Dir(mode(&meta))
            } else {
                Node::File(mode(&meta), std::fs::read(&full).unwrap())
            };
            out.insert(path.as_os_str().as_bytes().to_vec(), node);
        }
    }
    out
}

/// The walk a writable tree of `rev` has: directories 0755, files 0644 or 0755 by the blob's
/// mode, symlinks with their targets and gitlinks as empty directories.
fn expected(store: &GitStore, rev: &RevId) -> BTreeMap<Vec<u8>, Node> {
    let mut out = BTreeMap::new();
    for entry in store.list_tree(rev).unwrap() {
        let path = &entry.path.0;
        for (index, _) in path.iter().enumerate().filter(|(_, byte)| **byte == b'/') {
            out.insert(path[..index].to_vec(), Node::Dir(0o755));
        }
        let data = || store.read_blob(rev, &entry.path).unwrap().unwrap();
        let node = match entry.mode & 0o170_000 {
            0o100_000 if entry.mode & 0o111 != 0 => Node::File(0o755, data()),
            0o100_000 => Node::File(0o644, data()),
            0o120_000 => Node::Link(data()),
            0o160_000 => Node::Dir(0o755),
            other => panic!("mode {other:o}"),
        };
        out.insert(path.clone(), node);
    }
    out
}

/// How many regular files `walk` holds.
fn files(walk: &BTreeMap<Vec<u8>, Node>) -> usize {
    walk.values()
        .filter(|node| matches!(node, Node::File(..)))
        .count()
}

/// A blob of `data` in the fixture's source.
fn blob(fx: &Fixture, data: &[u8]) -> String {
    text(&run_fixture(
        fixture_command(Some(&fx.source)),
        &["hash-object", "-w", "--stdin"],
        data,
    ))
}

/// A local edit of a tree, at its path.
type LocalEdit = dyn Fn(&Path);

/// A fixture store, the runner directory it lives in and its snapshots, and a store the roots'
/// definitions are read from.
struct World {
    fx: Fixture,
    store: GitStore,
    definitions: GitStore,
    runner: PathBuf,
    key: RepoKey,
    snapshots: Snapshots,
}

impl World {
    fn new() -> World {
        let fx = Fixture::new();
        let store = fx.store("work");
        let definitions = fx.fetched_store("definitions");
        let runner = fx.dir.path().join("state");
        let key = RepoKey::new("work").unwrap();
        let snapshots = Snapshots::open(&snapshots_path(&runner, &key)).unwrap();
        World {
            fx,
            store,
            definitions,
            runner,
            key,
            snapshots,
        }
    }

    /// The definitions of every root: `dir` of the fixture's `side`, `deep.txt` and
    /// `nested.txt`.
    fn source(&self) -> DefinitionsSource<'_> {
        DefinitionsSource {
            store: &self.definitions,
            rev: self.fx.side.clone(),
            path: "dir".to_owned(),
        }
    }

    /// A new work root `name` with a tree for the store's key.
    fn root(&self, name: &str) -> WorkRoot {
        WorkRoot::create(
            &self.runner,
            &WorkName::new(name).unwrap(),
            std::slice::from_ref(&self.key),
            &self.source(),
        )
        .unwrap()
    }

    /// A new work root `name` holding a copied tree of `rev`.
    fn tree(&self, name: &str, rev: &RevId) -> (WorkRoot, Workspace) {
        let root = self.root(name);
        let (workspace, _) = root
            .clone_tree(
                &self.snapshots,
                &self.store,
                rev,
                &self.key,
                CloneMode::CopyOnly,
            )
            .unwrap();
        (root, workspace)
    }

    /// A commit with every kind of entry: plain, executable and nested files, a symlink and a
    /// gitlink; six regular files.
    fn every_kind(&self) -> RevId {
        let fx = &self.fx;
        let file = |data: &[u8]| blob(fx, data);
        let deep = mktree(fx, &[("100644", "blob", &file(b"x\n"), b"x")]);
        let dir = mktree(
            fx,
            &[
                ("100644", "blob", &file(b"nested\n"), b"nested.txt"),
                ("100644", "blob", &file(b"other\n"), b"other.txt"),
                ("040000", "tree", &deep, b"deep"),
            ],
        );
        let tree = mktree(
            fx,
            &[
                ("100644", "blob", &file(b"hello\n"), b"README"),
                ("100755", "blob", &file(b"#!/bin/sh\n"), b"run.sh"),
                ("100644", "blob", &file(b"\0\x01\x02"), b"extra.txt"),
                ("120000", "blob", &file(b"README"), b"link"),
                ("160000", "commit", GITLINK, b"sub"),
                ("040000", "tree", &dir, b"dir"),
            ],
        );
        hostile(fx, &self.store, "every-kind", &tree)
    }

    /// Commits A and B: B adds, modifies and deletes files, sets an executable bit, retargets a
    /// symlink, turns a file into a symlink, a file into a directory and a directory into a
    /// file, empties a directory by deletions, and turns a symlink into a directory holding the
    /// names its target holds.
    fn moves(&self) -> (RevId, RevId) {
        let fx = &self.fx;
        let file = |data: &[u8]| blob(fx, data);
        let keep = file(b"k\n");
        let exec = file(b"#!/bin/sh\n");
        let pair = mktree(
            fx,
            &[
                ("100644", "blob", &file(b"a\n"), b"a"),
                ("100644", "blob", &file(b"b\n"), b"b"),
            ],
        );
        let emptied = mktree(fx, &[("100644", "blob", &file(b"x\n"), b"x")]);
        let foo = file(b"fn foo() {}\n");
        let lib = mktree(fx, &[("100644", "blob", &foo, b"foo.rs")]);
        let vendor = mktree(fx, &[("040000", "tree", &lib, b"lib")]);
        let a = mktree(
            fx,
            &[
                ("100644", "blob", &keep, b"keep.txt"),
                ("100644", "blob", &file(b"old\n"), b"mod.txt"),
                ("100644", "blob", &file(b"bye\n"), b"gone.txt"),
                ("100644", "blob", &exec, b"exec.sh"),
                ("120000", "blob", &file(b"keep.txt"), b"link"),
                ("100644", "blob", &file(b"t\n"), b"tc"),
                ("100644", "blob", &file(b"file\n"), b"f2d"),
                ("040000", "tree", &pair, b"d2f"),
                ("040000", "tree", &emptied, b"emptied"),
                ("040000", "tree", &vendor, b"vendor"),
                ("120000", "blob", &file(b"vendor/lib"), b"lib"),
            ],
        );
        let inner = mktree(fx, &[("100644", "blob", &file(b"i\n"), b"inner.txt")]);
        let b = mktree(
            fx,
            &[
                ("100644", "blob", &keep, b"keep.txt"),
                ("100644", "blob", &file(b"new\n"), b"mod.txt"),
                ("100755", "blob", &exec, b"exec.sh"),
                ("120000", "blob", &file(b"mod.txt"), b"link"),
                ("120000", "blob", &file(b"keep.txt"), b"tc"),
                ("040000", "tree", &inner, b"f2d"),
                ("100644", "blob", &file(b"now a file\n"), b"d2f"),
                ("100644", "blob", &file(b"added\n"), b"added.txt"),
                ("040000", "tree", &vendor, b"vendor"),
                ("040000", "tree", &lib, b"lib"),
            ],
        );
        (
            hostile(fx, &self.store, "a", &a),
            hostile(fx, &self.store, "b", &b),
        )
    }
}

#[test]
fn work_root_has_its_directories() {
    let world = World::new();
    let name = WorkName::new("job-1").unwrap();
    let root = WorkRoot::create(
        &world.runner,
        &name,
        std::slice::from_ref(&world.key),
        &world.source(),
    )
    .unwrap();
    let path = world.runner.join("worktrees/job-1");
    assert_eq!(root.path(), path);
    assert_eq!(WorkRoot::path_in(&world.runner, &name), path);
    let mut tree = walk(&path);
    assert_eq!(
        tree.remove(&b"definitions"[..]),
        Some(Node::Dir(0o555)),
        "definitions/ is read-only"
    );
    assert_eq!(
        tree.remove(&b"definitions/deep.txt"[..]),
        Some(Node::File(0o444, b"d\n".to_vec()))
    );
    assert_eq!(
        tree.remove(&b"definitions/nested.txt"[..]),
        Some(Node::File(0o444, b"n\n".to_vec()))
    );
    let names: Vec<&[u8]> = tree.keys().map(Vec::as_slice).collect();
    assert_eq!(
        names,
        [
            &b"harness"[..],
            b"inputs",
            b"outputs",
            b"repos",
            b"repos/work",
            b"scratch",
            b"tools"
        ]
    );
    assert!(tree.values().all(|node| *node == Node::Dir(0o755)));
    assert_eq!(root.repo(&world.key), path.join("repos/work"));
    for (dir, part) in [
        (root.definitions(), "definitions"),
        (root.inputs(), "inputs"),
        (root.outputs(), "outputs"),
        (root.scratch(), "scratch"),
        (root.harness(), "harness"),
        (root.tools(), "tools"),
    ] {
        assert_eq!(dir, path.join(part));
    }
    let worktrees: Vec<_> = std::fs::read_dir(world.runner.join("worktrees"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(worktrees, [OsStr::new("job-1")], "no temporary is left");

    assert!(matches!(
        WorkRoot::create(&world.runner, &name, &[], &world.source()),
        Err(GitError::Exists(_))
    ));
    for refused in ["", ".x", "..", "a/b", "a\0b"] {
        assert!(WorkName::new(refused).is_err(), "{refused:?}");
    }
    assert_eq!(WorkName::new("job-2").unwrap().as_str(), "job-2");
}

#[test]
fn clone_tree_clones_every_file() {
    let world = World::new();
    let probe = world.fx.dir.path().join("probe");
    std::fs::write(&probe, b"probe").unwrap();
    if let Err(error) = clone_file(&probe, &world.fx.dir.path().join("probe-clone")) {
        assert!(clone_refused(&error), "the probe failed: {error:?}");
        eprintln!("skipped: the file system does not clone ({error})");
        return;
    }
    let rev = world.every_kind();
    let root = world.root("clone");
    let (workspace, report) = root
        .clone_tree(
            &world.snapshots,
            &world.store,
            &rev,
            &world.key,
            CloneMode::Auto,
        )
        .unwrap();
    let want = expected(&world.store, &rev);
    assert_eq!(files(&want), 6);
    assert_eq!(
        report,
        CloneReport {
            cloned: 6,
            copied: 0
        }
    );
    assert_eq!(walk(&workspace.path), want);
}

#[test]
fn clone_tree_copies_when_forced() {
    let world = World::new();
    let rev = world.every_kind();
    let root = world.root("copy");
    let (workspace, report) = root
        .clone_tree(
            &world.snapshots,
            &world.store,
            &rev,
            &world.key,
            CloneMode::CopyOnly,
        )
        .unwrap();
    assert_eq!(
        workspace,
        Workspace {
            path: root.repo(&world.key),
            parent: rev.clone(),
            mode: TreeMode::Writable,
        }
    );
    let want = expected(&world.store, &rev);
    assert_eq!(
        report,
        CloneReport {
            cloned: 0,
            copied: 6
        }
    );
    let tree = walk(&workspace.path);
    assert_eq!(tree, want);
    for node in tree.values() {
        if let Node::File(mode, _) = node {
            assert_ne!(mode & 0o200, 0, "a file is not writable");
        }
    }

    assert!(matches!(
        root.clone_tree(
            &world.snapshots,
            &world.store,
            &rev,
            &world.key,
            CloneMode::CopyOnly,
        ),
        Err(GitError::Exists(_))
    ));
    assert_eq!(walk(&workspace.path), want);
}

#[test]
fn failed_clones_fall_back_to_copies() {
    let world = World::new();
    let rev = world.every_kind();
    let root = world.root("fallback");
    let refusing = |source: &Path, dest: &Path| -> std::io::Result<()> {
        match source.file_name().unwrap().as_bytes() {
            b"README" | b"other.txt" => std::fs::copy(source, dest).map(|_| ()),
            b"run.sh" => Err(Errno::NOTSUP.into()),
            b"nested.txt" => Err(Errno::XDEV.into()),
            b"x" => {
                // A partial destination, which the fallback must clear.
                std::fs::write(dest, b"partial").unwrap();
                Err(Errno::NOTTY.into())
            }
            b"extra.txt" => Err(Errno::INVAL.into()),
            other => panic!("{other:?}"),
        }
    };
    let (workspace, report) = root
        .clone_tree_with(
            &world.snapshots,
            &world.store,
            &rev,
            &world.key,
            CloneMode::Auto,
            refusing,
        )
        .unwrap();
    assert_eq!(
        report,
        CloneReport {
            cloned: 2,
            copied: 4
        }
    );
    assert_eq!(walk(&workspace.path), expected(&world.store, &rev));

    let failing = world.root("failing");
    let result = failing.clone_tree_with(
        &world.snapshots,
        &world.store,
        &rev,
        &world.key,
        CloneMode::Auto,
        |_: &Path, _: &Path| Err(Errno::IO.into()),
    );
    assert!(matches!(result, Err(GitError::Io { .. })), "{result:?}");
    assert!(walk(&failing.repo(&world.key)).is_empty());
}

#[test]
fn move_matches_a_fresh_tree() {
    let world = World::new();
    let (a, b) = world.moves();
    let (_, mut tree) = world.tree("moved", &a);
    let changes = world
        .store
        .diff(&a, &b, Default::default(), &[])
        .unwrap()
        .files;
    for kind in [
        ChangeKind::Added,
        ChangeKind::Modified,
        ChangeKind::Deleted,
        ChangeKind::TypeChanged,
    ] {
        assert!(changes.iter().any(|change| change.kind == kind), "{kind:?}");
    }
    move_tree(&world.store, &mut tree, &b).unwrap();
    assert_eq!(tree.parent, b);
    let (_, fresh) = world.tree("fresh", &b);
    assert_eq!(walk(&tree.path), walk(&fresh.path));
    assert_eq!(walk(&tree.path), expected(&world.store, &b));
}

#[test]
fn move_renames_by_case() {
    let world = World::new();
    let fx = &world.fx;
    let hello = blob(fx, b"hello\n");
    let inner = mktree(fx, &[("100644", "blob", &blob(fx, b"a\n"), b"a")]);
    let upper = hostile(
        fx,
        &world.store,
        "upper",
        &mktree(
            fx,
            &[
                ("100644", "blob", &hello, b"README"),
                ("040000", "tree", &inner, b"Dir"),
            ],
        ),
    );
    let lower = hostile(
        fx,
        &world.store,
        "lower",
        &mktree(
            fx,
            &[
                ("100644", "blob", &hello, b"readme"),
                ("040000", "tree", &inner, b"dir"),
            ],
        ),
    );
    let (_, mut tree) = world.tree("case", &upper);
    move_tree(&world.store, &mut tree, &lower).unwrap();
    assert_eq!(tree.parent, lower);
    assert_eq!(walk(&tree.path), expected(&world.store, &lower));

    // `README` becomes a symlink and `readme` is added: where case is ignored both new names
    // find the one removed `README`, and the move is refused before it writes.
    let both = hostile(
        fx,
        &world.store,
        "both",
        &mktree(
            fx,
            &[
                ("120000", "blob", &blob(fx, b"Dir/a"), b"README"),
                ("100644", "blob", &hello, b"readme"),
                ("040000", "tree", &inner, b"Dir"),
            ],
        ),
    );
    let probe = fx.dir.path().join("Case-Probe");
    std::fs::write(&probe, b"").unwrap();
    let ignores_case = fx.dir.path().join("case-probe").exists();
    let (_, mut tree) = world.tree("case-both", &upper);
    let before = walk(&tree.path);
    let result = move_tree(&world.store, &mut tree, &both);
    if ignores_case {
        assert!(
            matches!(result, Err(GitError::LocalChange(_))),
            "{result:?}"
        );
        assert_eq!(walk(&tree.path), before);
        assert_eq!(tree.parent, upper);
    } else {
        result.unwrap();
        assert_eq!(walk(&tree.path), expected(&world.store, &both));
    }
}

#[test]
fn move_refuses_local_changes() {
    let world = World::new();
    let (a, b) = world.moves();
    let cases: [(&str, &LocalEdit); 8] = [
        ("modified", &|tree| {
            std::fs::write(tree.join("mod.txt"), b"local\n").unwrap();
        }),
        ("executable", &|tree| {
            std::fs::set_permissions(tree.join("exec.sh"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }),
        ("retargeted", &|tree| {
            std::fs::remove_file(tree.join("link")).unwrap();
            std::os::unix::fs::symlink("gone.txt", tree.join("link")).unwrap();
        }),
        ("added", &|tree| {
            std::fs::write(tree.join("added.txt"), b"local\n").unwrap();
        }),
        ("untracked", &|tree| {
            std::fs::write(tree.join("d2f/untracked"), b"local\n").unwrap();
        }),
        ("empty-under", &|tree| {
            std::fs::create_dir(tree.join("d2f/empty")).unwrap();
        }),
        ("empty-at", &|tree| {
            std::fs::create_dir(tree.join("added.txt")).unwrap();
        }),
        // A second name of a removed file, at a path B adds, is not the removed entry.
        ("hard-link", &|tree| {
            std::fs::hard_link(tree.join("gone.txt"), tree.join("added.txt")).unwrap();
        }),
    ];
    for (name, change) in cases {
        let (_, mut tree) = world.tree(name, &a);
        change(&tree.path);
        let before = walk(&tree.path);
        let result = move_tree(&world.store, &mut tree, &b);
        assert!(
            matches!(result, Err(GitError::LocalChange(_))),
            "{name}: {result:?}"
        );
        assert_eq!(walk(&tree.path), before, "{name}");
        assert_eq!(tree.parent, a, "{name}");
    }

    // A local change on a path the move does not touch is kept.
    let (_, mut tree) = world.tree("kept", &a);
    std::fs::write(tree.path.join("keep.txt"), b"local\n").unwrap();
    std::fs::write(tree.path.join("untracked"), b"mine\n").unwrap();
    move_tree(&world.store, &mut tree, &b).unwrap();
    let mut want = expected(&world.store, &b);
    want.insert(b"keep.txt".to_vec(), Node::File(0o644, b"local\n".to_vec()));
    want.insert(b"untracked".to_vec(), Node::File(0o644, b"mine\n".to_vec()));
    assert_eq!(walk(&tree.path), want);

    // A snapshot's read-only tree is never moved.
    let pinned = world.snapshots.snapshot(&world.store, &a).unwrap();
    let mut snapshot = (*pinned).clone();
    let before = walk(&snapshot.path);
    assert!(matches!(
        move_tree(&world.store, &mut snapshot, &b),
        Err(GitError::ReadOnlyTree(_))
    ));
    assert_eq!(walk(&snapshot.path), before);
    assert_eq!(snapshot.parent, a);
}

#[test]
fn move_refuses_unsafe_paths() {
    let world = World::new();
    let fx = &world.fx;
    let outside = fx.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("y"), b"y\n").unwrap();
    let x = blob(fx, b"x\n");
    let target = blob(fx, outside.as_os_str().as_bytes());
    let (a, _) = world.moves();
    let dotdot = hostile(
        fx,
        &world.store,
        "dotdot",
        &mktree(fx, &[("100644", "blob", &x, b"..")]),
    );
    let link_only = hostile(
        fx,
        &world.store,
        "link",
        &mktree(fx, &[("120000", "blob", &target, b"a")]),
    );
    let inner = mktree(fx, &[("100644", "blob", &x, b"x")]);
    let through_link = hostile(
        fx,
        &world.store,
        "through-link",
        &mktree(
            fx,
            &[
                ("120000", "blob", &target, b"a"),
                ("040000", "tree", &inner, b"a"),
            ],
        ),
    );
    let beside = hostile(
        fx,
        &world.store,
        "beside",
        &mktree(
            fx,
            &[
                ("100644", "blob", &x, b"a"),
                ("040000", "tree", &inner, b"a"),
            ],
        ),
    );
    let outside_before = walk(&outside);

    let (_, mut tree) = world.tree("beside", &a);
    let before = walk(&tree.path);
    let result = move_tree(&world.store, &mut tree, &beside);
    assert!(matches!(result, Err(GitError::UnsafePath(_))), "{result:?}");
    assert_eq!(walk(&tree.path), before);
    assert_eq!(tree.parent, a);

    let (_, mut tree) = world.tree("dotdot", &a);
    let before = walk(&tree.path);
    let result = move_tree(&world.store, &mut tree, &dotdot);
    assert!(matches!(result, Err(GitError::UnsafePath(_))), "{result:?}");
    assert_eq!(walk(&tree.path), before);
    assert_eq!(tree.parent, a);

    let (_, mut tree) = world.tree("through-link", &link_only);
    let before = walk(&tree.path);
    let result = move_tree(&world.store, &mut tree, &through_link);
    assert!(matches!(result, Err(GitError::UnsafePath(_))), "{result:?}");
    assert_eq!(walk(&tree.path), before);
    assert_eq!(walk(&outside), outside_before);

    let change =
        |path: &[u8], kind, old: Option<(u32, &str)>, new: Option<(u32, &str)>| FileChange {
            path: super::path(path),
            old_path: None,
            kind,
            old_mode: old.map(|(mode, _)| mode),
            new_mode: new.map(|(mode, _)| mode),
            old_blob: old.map(|(_, id)| RevId(id.to_owned())),
            new_blob: new.map(|(_, id)| RevId(id.to_owned())),
            lines: None,
        };
    let absolute = ChangeSet {
        files: vec![change(
            b"/absolute",
            ChangeKind::Added,
            None,
            Some((0o100_644, &x)),
        )],
        patch: None,
    };
    let through_deleted_link = ChangeSet {
        files: vec![
            change(b"a", ChangeKind::Deleted, Some((0o120_000, &target)), None),
            change(b"a/y", ChangeKind::Deleted, Some((0o100_644, &x)), None),
        ],
        patch: None,
    };
    for (name, changes) in [
        ("absolute", absolute),
        ("through-deleted-link", through_deleted_link),
    ] {
        let (_, tree) = world.tree(&format!("set-{name}"), &link_only);
        let before = walk(&tree.path);
        let result = apply(&world.store, &tree.path, &changes);
        assert!(
            matches!(result, Err(GitError::UnsafePath(_))),
            "{name}: {result:?}"
        );
        assert_eq!(walk(&tree.path), before, "{name}");
        assert_eq!(walk(&outside), outside_before, "{name}");
    }
}

#[test]
fn remove_leaves_nothing() {
    let world = World::new();
    let rev = world.every_kind();
    let outside = world.fx.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), b"kept\n").unwrap();
    let (root, tree) = world.tree("gone", &rev);
    let other = world.root("other");
    let read_only = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    std::fs::create_dir(root.scratch().join("locked")).unwrap();
    std::fs::write(root.scratch().join("locked/file"), b"f\n").unwrap();
    read_only(&root.scratch().join("locked/file"), 0o444);
    read_only(&root.scratch().join("locked"), 0o555);
    read_only(&root.scratch(), 0o555);
    read_only(&tree.path.join("dir/deep"), 0o555);
    read_only(&tree.path.join("dir"), 0o555);
    std::os::unix::fs::symlink(&outside, root.outputs().join("outside")).unwrap();
    assert_eq!(
        mode(&std::fs::symlink_metadata(root.definitions()).unwrap()),
        0o555,
        "the root's read-only definitions/ is removed too"
    );

    let name = WorkName::new("gone").unwrap();
    WorkRoot::remove(&world.runner, &name).unwrap();
    assert!(std::fs::symlink_metadata(root.path()).is_err());
    let left: Vec<_> = std::fs::read_dir(world.runner.join("worktrees"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, [OsStr::new("other")]);
    assert_eq!(std::fs::read(outside.join("kept")).unwrap(), b"kept\n");
    assert_eq!(walk(other.path()).len(), 10);
    WorkRoot::remove(&world.runner, &name).unwrap();
}

#[test]
fn clones_leave_no_pin() {
    let world = World::new();
    let rev = world.every_kind();
    let root = world.root("pins");
    root.clone_tree(
        &world.snapshots,
        &world.store,
        &rev,
        &world.key,
        CloneMode::CopyOnly,
    )
    .unwrap();
    assert_eq!(world.snapshots.pinned(), 0);
    assert_eq!(
        std::fs::read_dir(world.snapshots.root()).unwrap().count(),
        0
    );

    let failing = world.root("pins-failing");
    let result = failing.clone_tree_with(
        &world.snapshots,
        &world.store,
        &rev,
        &world.key,
        CloneMode::Auto,
        |_: &Path, _: &Path| Err(Errno::IO.into()),
    );
    assert!(result.is_err());
    assert_eq!(world.snapshots.pinned(), 0);
    assert_eq!(
        std::fs::read_dir(world.snapshots.root()).unwrap().count(),
        0
    );
}

#[test]
fn an_emptied_tree_clones_again_to_exactly_the_snapshot() {
    let world = World::new();
    let rev = world.every_kind();
    let outside = world.fx.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), b"kept\n").unwrap();
    let (root, tree) = world.tree("again", &rev);
    std::fs::write(tree.path.join("README"), b"edited\n").unwrap();
    std::fs::write(tree.path.join("added.txt"), b"added\n").unwrap();
    std::fs::remove_file(tree.path.join("extra.txt")).unwrap();
    std::os::unix::fs::symlink(&outside, tree.path.join("escape")).unwrap();
    std::fs::set_permissions(
        tree.path.join("dir/deep"),
        std::fs::Permissions::from_mode(0o555),
    )
    .unwrap();

    root.empty_tree(&world.key).unwrap();
    let emptied = std::fs::symlink_metadata(root.repo(&world.key)).unwrap();
    assert!(emptied.is_dir());
    assert_eq!(mode(&emptied), 0o755);
    assert_eq!(std::fs::read_dir(root.repo(&world.key)).unwrap().count(), 0);
    assert_eq!(std::fs::read(outside.join("kept")).unwrap(), b"kept\n");

    let (workspace, _) = root
        .clone_tree(
            &world.snapshots,
            &world.store,
            &rev,
            &world.key,
            CloneMode::CopyOnly,
        )
        .unwrap();
    assert_eq!(walk(&workspace.path), expected(&world.store, &rev));
}
