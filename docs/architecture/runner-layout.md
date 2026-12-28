# Runner layout

The runner directory is the directory a runner daemon, `mintswarm-runner run`, owns: its config, its identity, its local store, its socket and the git stores of the repositories it works on. This document describes the stores under `repos/`: which repositories get one, how they are keyed, and what a location that cannot have one does. The job tools socket under `run/` is in [job-tools.md](job-tools.md), and the answers that name the repositories are in the [runner protocol](runner-protocol.md).

## Where it lives

- [`crates/runner/src/exec/git/repo_stores.rs`](../../crates/runner/src/exec/git/repo_stores.rs): `RepoStores`, the store set, with `ensure`, `store_for`, `fetch`, `push_change_branch` and `code_stores`, `derived_key`, `RepoStoreError`, and `held_code_stores`, which lists the directory's code stores as `HeldCodeStore`s for `Register` and `Hello`.
- [`crates/runner/src/exec/git/store.rs`](../../crates/runner/src/exec/git/store.rs): `GitStore::create` and `open`, which make and check one store, and `store_path`.
- [`crates/runner/src/daemon/repo_stores.rs`](../../crates/runner/src/daemon/repo_stores.rs): `StoreTask`, the daemon's task that rebuilds the set at each adoption and fetches each location's ref.
- [`crates/runner/src/exec/git/location.rs`](../../crates/runner/src/exec/git/location.rs): `GitLocationReader::through_stores`, which reads a location through the store of its repository.
- [`crates/runner/src/exec/git/tests/repo_stores.rs`](../../crates/runner/src/exec/git/tests/repo_stores.rs), [`crates/runner/src/exec/git/tests/location.rs`](../../crates/runner/src/exec/git/tests/location.rs) and [`crates/runner/tests/daemon.rs`](../../crates/runner/tests/daemon.rs): the tests, on temporary runner directories, against a local TLS git server, and through the daemon.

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

## Decisions

- Locations come in `RegisterResponse` and `HelloAccepted`, and a location on a code repository's branch shares that repository's store, while a store of a separate repository is held but not listed: [#914, maintainer answers to q1 and q2](https://github.com/mintswarm/mintswarm/issues/914#issuecomment-8119728069).
- The store per location repository, its derived key and the clash rule: [#914's approved decomposition](https://github.com/mintswarm/mintswarm/issues/914#issuecomment-8120591393), child `location-stores` ([#2366](https://github.com/mintswarm/mintswarm/issues/2366)).
