# Runner layout

The runner directory is the directory a runner daemon, `mintswarm-runner run`, owns: its config, its identity, its local store, its socket and the git stores of the repositories it works on. This document describes the stores under `repos/`: which repositories get one, how they are keyed, and what a location that cannot have one does; and the [work roots](#work-roots) under `worktrees/`, where each work item's trees and files live. The job tools socket under `run/` is in [job-tools.md](job-tools.md), and the answers that name the repositories are in the [runner protocol](runner-protocol.md).

## Where it lives

- [`crates/runner/src/exec/git/repo_stores.rs`](../../crates/runner/src/exec/git/repo_stores.rs): `RepoStores`, the store set, with `ensure`, `store_for`, `fetch`, `push_change_branch` and `code_stores`, `derived_key`, `RepoStoreError`, and `held_code_stores`, which lists the directory's code stores as `HeldCodeStore`s for `Register` and `Hello`.
- [`crates/runner/src/exec/git/store.rs`](../../crates/runner/src/exec/git/store.rs): `GitStore::create` and `open`, which make and check one store, and `store_path`.
- [`crates/runner/src/daemon/repo_stores.rs`](../../crates/runner/src/daemon/repo_stores.rs): `StoreTask`, the daemon's task that rebuilds the set at each adoption and fetches each location's ref.
- [`crates/runner/src/exec/git/location.rs`](../../crates/runner/src/exec/git/location.rs): `GitLocationReader::through_stores`, which reads a location through the store of its repository.
- [`crates/runner/src/exec/git/work_root.rs`](../../crates/runner/src/exec/git/work_root.rs): `WorkRoot`, with `create`, `remove`, `empty_tree`, `clone_tree` and `definitions`, `WorkName`, `DefinitionsSource`, and beneath it `clone.rs`, the clone walk with `CloneMode` and `CloneReport`, and `move_tree.rs`, `move_tree`.
- [`crates/runner/src/exec/git/snapshot.rs`](../../crates/runner/src/exec/git/snapshot.rs): `write_location_tree`, which writes a commit's tree under a location path, with the path stripped, read-only into a directory.
- [`crates/runner/src/harness/exclude.rs`](../../crates/runner/src/harness/exclude.rs): `exclude` and `unexclude`, which add and drop the lines of [harness files](#harness-files) in the exclude file of the git work tree they are rendered into.
- [`crates/runner/src/exec/git/tests/repo_stores.rs`](../../crates/runner/src/exec/git/tests/repo_stores.rs), [`crates/runner/src/exec/git/tests/location.rs`](../../crates/runner/src/exec/git/tests/location.rs), [`crates/runner/src/exec/git/tests/work_root.rs`](../../crates/runner/src/exec/git/tests/work_root.rs), [`crates/runner/src/exec/git/tests/work_root_item.rs`](../../crates/runner/src/exec/git/tests/work_root_item.rs), [`crates/runner/src/exec/git/tests/definitions.rs`](../../crates/runner/src/exec/git/tests/definitions.rs) and [`crates/runner/tests/daemon.rs`](../../crates/runner/tests/daemon.rs): the tests, on temporary runner directories, against a local TLS git server, and through the daemon.

## The stores

Each store is a bare repository at `repos/<key>.git`, with mode 0700, as `GitStore::create` makes it: neither shallow nor partial, with no alternates and no attributes of its own. No store holds two repositories. A repository normally has one store; the exception is a current code repository whose store under an earlier key is [left alone](#the-owner-record), which is in two stores until the old one is removed.

The daemon's store task builds the set each time the session adopts a `RegisterResponse` or a `HelloAccepted`, from the answer's repositories and its definitions and settings locations:

- **Code repositories.** Each code repository has a store under the repo key the plane gives it: `repos/<repo-key>.git`.
- **A location on a code repository.** A location whose remote names a code repository's repository shares that repository's store, on any ref. The remote is read with `RemoteRepository::parse` on the runner's git host, and the host and `owner/name` are compared ignoring ASCII case.
- **Location stores.** A location in any other repository has a location store under its derived key: `owner--name` from the location's remote, in lower case, such as `repos/acme--config.git`. Two repositories of one name and different owners get two stores.

## The clash rule

When a location's derived key equals a code repository's repo key, ignoring ASCII case, the location gives way: no store is created for it, the runner logs the clash with both keys and both repositories, and the code repository keeps its store unchanged. A read of that location fails with `RepoReadError::Transport`, whose text names the key and both repositories, and a push for it is refused with the same clash.

## The owner record

Each store records the repository it holds in the `mintswarm.repository` key of its own config: the folded `host/owner/name`, such as `github.com/acme/config`, or the remote's text when it does not parse. The store task writes it when it creates a store, and into an existing store that has none. A code store also records the code repository's remote, as the answer's text, in `mintswarm.remote`, and its work branch in `mintswarm.work-branch`. The store task writes both into each code store of the answer at each adoption, each only when it differs from what is held, and clears both from every other `repos/<key>.git`, a store left alone under another code repository's key included, so a location store never holds them. `Register` and every `Hello` list the stores that hold that record ([runner-protocol.md](runner-protocol.md#session)).

When an existing store is recorded for another repository, one test decides, so that two repositories never share one store, across answers as well as within one:

- **For a code repository,** when the recorded repository is not a code repository of the current answer, the store gives way. It is renamed to `repos/<key>.git.displaced-<n>`, with the lowest `<n>` free, so its contents are kept, and the code repository's store is created under the key. A location on the displaced repository then clashes with that code repository, under the clash rule.
- When the recorded repository is a code repository of the current answer, under any key, the store is left alone, and the code repository now asking for the key gets no store. The recorded repository also gets a store under its current key, so it is in two stores until the old one is removed.
- **For a location,** the location gives way: it gets no store, and its reads and pushes fail as a clash does.

Each case is logged with both repositories, and a displacement with the new path. Displaced paths do not end in `.git`, so nothing that lists stores by `<key>.git` reads them as stores.

## A remote that does not parse

A location whose remote does not name a repository on the runner's git host gets no store, and the runner logs it. A read of that location, matched by its ref and path, fails with `RepoReadError::Transport`, whose text names the location's role and its remote, and a push for it is refused the same way. A location no answer names reads as `RepoReadError::OutOfRepository`.

## Fetches and pushes

At each adoption, for each location that has a store, the store task requests an unfenced fetch credential for the location's role from the session, and fetches the location's ref into its store, to `refs/mintswarm/fetched/<role>/heads/<ref>`. A failure is logged, naming no token, and the next adoption tries again. Code repositories' work branches are not fetched here.

`GitLocationReader::through_stores` reads a location at a commit through the store of its repository, in tree or not. The tools' checkout reader, `GitLocationReader::new`, reads only the in-tree locations of its code repository, and refuses any other with `RepoReadError::OutOfRepository`.

`RepoStores::push_change_branch` pushes a commit of a location's store to a named change branch on the location's remote, with a lease when one is given. Its caller requests and fences the credential.

Stores are never deleted, displaced ones included.

## Work roots

A work root is `worktrees/<work>/` in the runner directory, and holds everything one work item makes:

- `repos/<repo-key>/`: a writable tree of a commit of that repository. Which repositories get a tree depends on the item's kind:
  - a design or plan item gets a tree for every repository whose repository file declares one of the item's components, and for no other repository;
  - an implementation item gets the tree of its one repository only;
- `definitions/`: the files of the definitions location at the item's pinned definitions commit, relative to the location's path, beside `repos/` and never inside a tree. Files are 0444, or 0555 when executable, and directories 0555;
- `inputs/`, `outputs/`, `scratch/`, `harness/` and `tools/`, created empty.

`<work>` is a name the caller gives, such as a job id, checked as one path component as a repo key is: never empty, never starting with `.`, and with no `/` or NUL. `WorkRoot::create` makes `worktrees/` with mode 0700 when it is missing, refuses a root that already exists, and builds the new root with mode 0700, its own directories with 0755, and `definitions/` and the directories under it with 0555, in a temporary sibling that it renames into place, so a failed create leaves nothing.

The caller names the definitions as a `DefinitionsSource`: a store, the definitions commit (`StageJob.instructions`) and the location's path. `DefinitionsSource::through_stores` takes the store `RepoStores::store_for` gives for the location, so a location on a code repository is read through the shared code store and one in a separate repository through its location store. `write_location_tree` writes it into `definitions/` of the temporary sibling before the rename, for `WorkRoot::create` and `WorkRoot::create_for_item` alike, so no root exists without it. A commit the store lacks, a location path under which the commit holds nothing, and a symlink under the location refuse the root and leave nothing. `WorkRoot::remove` makes the read-only directories writable before it removes them.

`item_repos` chooses the trees from the item's kind and components. It reads each component's repository from the `components` of each repository's `repositories/<repo-key>.yaml`, never from a repository's view, which lists every repository's components; the project config loader refuses a component that two repository files declare, so each component has one repository. It refuses an item with no components, a component no repository file declares, and an implementation item whose components span repositories (admission refusing such an item is [#912](https://github.com/mintswarm/mintswarm/issues/912)'s). `WorkRoot::create_for_item` makes the root with exactly those trees. The caller gives a `RepoSource` per repository, its store, its snapshots and the commit, and a repository with no source is refused before anything is made. Every tree is filled in the temporary sibling, and the root is renamed into place only when all are full, so no root appears under its final name half filled. A failed clone or rename removes the temporary, and a failed removal is reported with the path it left.

`WorkRoot::clone_tree` fills an empty `repos/<repo-key>/` from the commit's read-only snapshot under `snapshots/<repo-key>/<commit>`, pinned in the runner's snapshot cache only while the walk runs. The walk never follows a symlink:

- each regular file is cloned copy-on-write, with `fclonefileat` on Apple systems and `FICLONE` on Linux;
- a clone the file system refuses (`ENOTSUP`, `EOPNOTSUPP`, `EXDEV`, `ENOTTY` or `EINVAL`) becomes a copy of that file, and any other failure empties `repos/<repo-key>/` again;
- symlinks are recreated from their targets and gitlinks become empty directories;
- files get mode 0644, or 0755 when executable, and directories 0755.

`WorkRoot::empty_tree` removes `repos/<repo-key>/` without following a symlink and makes it empty again, with mode 0755; the [attempt supervisor](harness-adapters.md#supervision) empties and clones the tree again before each attempt.

The walk reports how many files it cloned and how many it copied, symlinks and gitlinks not counted, and returns the tree as a writable `Workspace` whose parent is the commit. `CloneMode::CopyOnly` copies every file without trying a clone.

`move_tree` takes a writable tree to a later commit in place, by the diff between the two with renames off, and refuses a read-only tree. It checks every path the diff touches before its first write, so a refused move leaves the tree as it was:

- every path must be a safe tree path, as a snapshot's are, and no new entry may lie under another new entry;
- a path the move removes or replaces is refused as unsafe when a directory above it on disk is a symlink or anything but a directory, and as a local change when its type, executable bit, bytes or link target differ from the old commit's, or when it is a gitlink's directory that is not empty;
- a path the move adds is refused as unsafe when a directory above it on disk is a symlink or a file the move does not remove. Under an entry the move removes, such as a symlink that becomes a directory, nothing more is looked up. Otherwise its own entry must be absent, removed by the move, or a directory that holds removed paths alone: it and each directory under it hold at least one, and its every other entry is one. Anything else there is a local change;
- an entry on disk counts as removed when it is at a removed path, or when it has the device and inode of a removed path's entry and is a directory or has one link only. This is what a file system that ignores case shows when a commit renames `README` to `readme`. Each removed entry stands for one new name only, so a commit that keeps `README` as a symlink and adds `readme` is refused there as a local change. A commit that adds `README` and `readme` from nothing cannot be written on such a file system at all, by a move or by a snapshot.

It then removes the removed paths deepest first, removes the directories that left empty, leaves first, and writes the new entries in path order with the clone's modes, replacing each file rather than writing through it, and sets the tree's parent to the new commit. Paths the diff does not touch keep their local changes.

`WorkRoot::remove` removes the root and everything in it, every tree it holds included, making each directory writable first and never following a symlink; a missing root is not an error. The job loop that creates and removes roots is planned.

## Harness files

A harness file is a file rendered for a harness into a git work tree it runs in, such as a per-job agent, as opposed to one of the tree's committed files. Each one is listed in the exclude file git reads for that tree, the file `git rev-parse --git-path info/exclude` names, which in a linked worktree is the common directory's. So `git status` in the tree does not report it, and no commit from the tree holds it.

- **The line.** Each path is one line, anchored at the top of the work tree: `/`, the rendering directory's prefix in the tree, and the path, with every `\`, `*`, `?` and `[` and each trailing space escaped by a backslash, so the line matches that one path only. A path that holds a line end is refused.
- **Once per path.** Only the lines the file lacks are added, so rendering the same files again adds nothing. Every other line is kept. The file is locked while it is read and changed.
- **Removal.** A harness file's line is dropped when the file is removed.
- **Committed files.** They are left alone: nothing is untracked or deleted, and git ignores an exclude line for a tracked path.
- **Writers.** The one writer today is [`tool job-agent`](job-tools.md#tool-job-agent), whose directory is covered when it is a git work tree. A directory outside a git work tree gets its agent and no exclude line.
- **Work-root trees.** The trees under `repos/<repo-key>/` hold no git directory yet, so nothing is excluded there. The Claude Code adapter writes its files, such as `mcp.json`, into the work root's `harness/`, outside every tree.

## Decisions

- Locations come in `RegisterResponse` and `HelloAccepted`, and a location on a code repository's branch shares that repository's store, while a store of a separate repository is held but not listed: [#914, maintainer answers to q1 and q2](https://github.com/mintswarm/mintswarm/issues/914#issuecomment-8119728069).
- The store per location repository, its derived key and the clash rule: [#914's approved decomposition](https://github.com/mintswarm/mintswarm/issues/914#issuecomment-8120591393), child `location-stores` ([#2366](https://github.com/mintswarm/mintswarm/issues/2366)).
- Work roots under `worktrees/<work>/`, their trees cloned from snapshots with a copy as the fallback, moved in place and removed with the root: [#683's approved decomposition](https://github.com/mintswarm/mintswarm/issues/683#issuecomment-7234811895), child `work-roots` ([#689](https://github.com/mintswarm/mintswarm/issues/689)).
- A work root holds a tree for every repository a design or plan item's components belong to, and the tree of its one repository for an implementation item: [#914's approved decomposition](https://github.com/mintswarm/mintswarm/issues/914#issuecomment-8120591393), child `work-root-repos` ([#2368](https://github.com/mintswarm/mintswarm/issues/2368)).
- Every work root holds the pinned definitions read-only at `definitions/`, whether the definitions location is in a code repository's tree or in a separate repository: [#914's approved decomposition](https://github.com/mintswarm/mintswarm/issues/914#issuecomment-8120591393), child `definitions-dir` ([#2369](https://github.com/mintswarm/mintswarm/issues/2369)).
- Harness files are listed in the exclude file of the git work tree they are rendered into and never committed, the tree being the job-agent directory when it is a git work tree: [#914's approved decomposition](https://github.com/mintswarm/mintswarm/issues/914#issuecomment-8120591393), child `harness-exclude` ([#2370](https://github.com/mintswarm/mintswarm/issues/2370)), and the [#2370 Q&A record](https://github.com/mintswarm/mintswarm/issues/2370).
