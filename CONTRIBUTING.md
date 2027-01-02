# Contributing to mintswarm

mintswarm is fair source under FSL-1.1-ALv2. Every contribution needs a signed CLA; see below.

## Contributor licence agreement

Every contribution needs a signed [contributor licence agreement](CLA.md), so it can also flow into the commercial edition. You keep the copyright in your work. To sign, post this line, exactly as written, on its own line in your pull request's description or in a comment on it, where it shows when the page is rendered (a line inside an HTML comment, as in the pull request template, does not count):

```
I have read the mintswarm CLA 1.0 and agree to its terms.
```

This project's rule for who signs on a pull request:

- The person who opens the pull request always signs, unless their account is a bot (a login ending in `[bot]`, the mintswarm Apps among them) or a login listed as exempt.
- Every author and co-author of a commit in the pull request signs too, each under their own GitHub account.
- A commit authored by a bot or an exempt account is exempt only when GitHub verified it and that same account committed it; `web-flow` never counts as that committer. Any other such commit counts as its verified committer's, when that committer is neither a bot nor `web-flow`, and otherwise as the pull request author's, who signs for it.
- Of the co-author trailers, only those whose e-mail is listed as exempt are exempt, such as those of AI assistants (for example `Co-authored-by: Claude <noreply@anthropic.com>`).

The CLA's versions, their sign-off lines and the exempt logins and trailers are configured under `contributions.cla` in `.mintswarm/config.yaml`. A signature covers your later pull requests until the CLA's version changes. Nothing else runs on an external pull request (no triage, review or CI) until everyone has signed.

## Branching model

Trunk-based: `master` is the only long-lived branch of the code, always builds, always passes the gates, and is releasable at any commit. It is also this repository's work branch, the branch the factory integrates into, named in `.mintswarm/dogfood/project-setup.yaml`.

| Branch | Purpose | Lifetime |
| --- | --- | --- |
| `master` | trunk; every change lands here through a PR | permanent |
| `<type>/<issue>-<slug>` | one change by a person | days, deleted on merge |
| `mintswarm/<id>-<slug>` | **reserved** for the factory's own job branches | managed by mintswarm |
| `mintswarm-memories` | **reserved**: the memory store, an orphan branch that never merges into `master`; only the keeper merges into it, through PRs | permanent, managed by mintswarm |
| `mintswarm-memory-change/<hash>` | **reserved**: one memory change, the head of a PR into `mintswarm-memories`; only the bee writes it | managed by mintswarm |
| `release/<major>.<minor>` | patch line for an already-released version, cut from its tag only when a fix must ship without what is on `master` | until that line is unsupported |

### Topic branches

Name them `<type>/<issue>-<slug>`, lower case, hyphens:

```
feat/12-runner-stream-client
fix/31-lease-renewal-race
docs/7-branching-guidelines
exp/3-claude-headless-interrupt
```

`<type>` is one of `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `ci`, `chore`, `exp`. `<issue>` is the GitHub issue number; omit it only for trivial changes (`chore/bump-tokio`).

- Keep branches short-lived: aim to merge within a few days. Large work lands in steps behind a disabled code path or config flag, not on a long-running branch.
- Rebase on `master` to pick up changes; do not merge `master` into your branch.
- Force-push your own topic branch freely (`--force-with-lease`); never anyone else's.
- `exp/*` branches hold spikes that are thrown away. They never merge: the findings go to the spike's issue, and what they settle goes into `docs/architecture/` through a normal PR. Experimental code worth keeping lands in [`experiments/`](experiments/README.md) instead, through a PR that touches nothing else and needs no person's approval. Production code never depends on it.

### Reserved prefix

`mintswarm/*` belongs to the factory: see the Design issue [#3](https://github.com/mintswarm/mintswarm/issues/3) and its artifact "mintswarm design", and `.mintswarm/pipelines/agents/implement.md`. Only mintswarm writes these branches: its runner creates and pushes them, and its implement stage commits on its own job's branch. People never create, push to or rebase them. The `mintswarm-factory-branches` ruleset enforces this: only the GitHub App that mintswarm pushes with, the bee App (see `.mintswarm/dogfood/github/README.md`, Roles), may create, update or force-push them. Their deletion is in a ruleset of its own, `mintswarm-branch-deletion`, which covers `mintswarm/*` and `mintswarm-glossary/*` with the bee and the keeper as its bypass actors: GitHub deletes a merged PR's head branch as the actor that merged it, so the branch is deleted whether the bee or the keeper merged it, and the keeper still cannot create or push one.

`mintswarm-glossary/*` is mintswarm's too: the bee pushes glossary PRs there (`mintswarm-runner tool glossary propose`), and the `mintswarm-glossary-branches` ruleset lets only the bee create, update or force-push them; `mintswarm-branch-deletion` lets the bee and the keeper delete them, so a glossary PR's branch is deleted when the keeper merges it.

`mintswarm-memories` and `mintswarm-memory-change/*` are mintswarm's too, and `mintswarm-server project setup memories` creates both rulesets that guard them (see `crates/server/README.md`). The memory store branch `mintswarm-memories` is an orphan branch, created by the bee; the `mintswarm-memory-store` ruleset refuses its deletion, force-pushes and direct updates and requires a PR for every change, with no review required, and only the keeper App bypasses it, by merging a PR. The bee pushes each memory change to a `mintswarm-memory-change/*` branch, and the `mintswarm-memory-change-branches` ruleset lets only the bee create, update or force-push them; it has no deletion rule, so the keeper can delete a merged change branch.

### Stacked changes

When one change depends on another unmerged one, base the second PR on the first branch and say so in its description. After the first merges, rebase the second onto `master` and retarget it.

## Commits

[Conventional Commits](https://www.conventionalcommits.org/), with the issue's components as scope:

```
feat(runner): reconnect and replay job events after stream loss
feat(domain,agents): an issue carries one or more components
fix(core): renew leases on heartbeat, not on claim
docs(docs): describe the repository layout
```

Scopes are the project's components, defined under `components` in `.mintswarm/config.yaml`: CI workflows and repository tooling use `tooling`, `docs/` and the top-level documents use `docs`. The scope is the issue's components, comma-separated in the issue's order with no spaces, such as `feat(domain,agents): …`. A change that also touches the `shared` paths listed in that file takes the scope of the components it is made for; a change confined to `shared` paths has no scope (`chore: bump tokio`). A breaking change to a contract (proto, migration semantics, config schema, job MCP tools) carries `!` and a `BREAKING CHANGE:` footer.

Inside a topic branch commits can be as small as you like; the PR title is what lands on `master`.

## Pull requests

- Every change reaches `master` through a PR; no direct pushes, including from maintainers.
- **Squash merge only.** The PR title becomes the commit subject, so it must be a valid Conventional Commit; no check verifies the title yet. The changelog is generated from these subjects.
- One logical change per PR. A refactor that a feature needs goes in its own PR first.
- Link the issue (`Closes #12`). Describe what changed, why, and how it was verified; the pull request template (`.github/pull_request_template.md`) lays this out.
- Required before merge: one approving review from a Code Owner (`.github/CODEOWNERS`), and all conversations resolved. The gate checks run on every PR, and keeping them green with the branch up to date with `master` is expected but not yet enforced.
- A change to a contract (anything under `api/`, `crates/core/migrations/`, or the job MCP tool list) states its compatibility impact in the description.
- The repository holds the current and approved target state, never history. A change that alters how the system works updates `docs/architecture/` in the same PR; the reasoning goes in the PR description or the issue, never in a file of its own.

## `master` protection

The `master` ruleset requires:

- a pull request with one approving review, including review from Code Owners (`.github/CODEOWNERS`); stale approvals are dismissed on push
- all review conversations resolved
- squash merge as the only allowed method, and linear history
- no force-push and no deletion

The repository Admin role and the `mintswarm-dev-steward` GitHub App may bypass the ruleset, each for pull requests only; nothing else bypasses it, and no one pushes to `master` directly. The maintainer's own PRs, whose only code owner is their author, merge through the Admin bypass without an approving review, and GitHub logs each use of either bypass.

`mintswarm-dev-steward` is mintswarm's landing identity: its bypass merges the `mintswarm/*` PRs the maintainer has approved in the session, and `.mintswarm/dogfood/github/land.py` is the only script that acts as it. Removing the steward's entry from the `master` ruleset's bypass list is the kill switch: GitHub then refuses its merges. Its setup and the hard stop are in the [Steward section of the GitHub README](.mintswarm/dogfood/github/README.md#steward).

This factory's ownership policy, `installation.ownership` in the host's `mintswarm.yaml`, has `changes: github`, the default, and no `bypass_by_owner`. GitHub's own rules for `master` decide which merges move the accepted state forward, and `mintswarm-server setup ownership` sets the policy on the factory's host ([Setting up ownership](docs/architecture/authentication.md#setting-up-ownership-setup-ownership)). Under `changes: reviewed`, the maintainer's own merges through the Admin bypass, which carry no approving review, would count only with `bypass_by_owner: true`.

The repository settings, outside the ruleset, allow squash merge only and delete head branches after merge.

The `gates` workflow (`.github/workflows/gates.yml`) reports one status check per selected `pipeline.gates.run` entry in `.mintswarm/config.yaml`, named after the gate. A push to `master` and a daily scheduled run (`17 4 * * *`) run every gate. A PR runs only the gates its change can affect: a gate runs when a path changed since the merge base matches one of its `paths`, when it declares neither `paths` nor `crates` (`whitespace`, which always runs), or, for every gate, when a changed path matches `pipeline.gates.run_all` or is `.mintswarm/config.yaml`. The `pipeline.gates` block of the PR's merge commit picks the selector. When no gate in it declares `crates` and it has no `crate_inputs`, `.mintswarm/dogfood/gate-match.py` as the PR's base commit holds it selects, by the path rule of `mintswarm-runner tool gate-select`, with no Rust build. Otherwise `mintswarm-runner tool gate-select` itself selects, crates included, reading the declarations and the crate graph at the merge base in a clean worktree of it. That runner is built from the merge base's sources: `gates-matrix` restores it from the Actions cache under the key of the `runner-key` action (`.github/actions/runner-key/`), and on a miss builds it at the merge base; a PR's run never saves to the cache. The `runner-cache` workflow (`.github/workflows/runner-cache.yml`) warms the cache: on each push to `master` and daily, it builds the runner at that commit on a miss and saves it under the same key. Where a selection leaves `{packages}` or `{lib_packages}` in a gate's command, as every full run does, it becomes `--workspace`. When the base has no `gate-match.py`, there is no merge base, the runner cannot be restored or built, or a selector fails, every gate runs. Gates left out get no check, and the job summary lists every gate with its reason and crates, the selector, whether the runner came from the cache, and a full run's cause. Before any gate runs, the workflow's `gates-matrix` job builds that list and reports its own check; if it fails, for example on a malformed `pipeline.gates.run`, no gate runs. The `gates` check succeeds only when `gates-matrix` and every selected gate succeeded, and stands for the whole run; no `pipeline.gates.run` entry may be named `gates` or `gates-matrix`. A new commit on a PR cancels that PR's unfinished run, while a run on `master` and the daily run are never cancelled by a later one; the `gates` check does not run in a cancelled run. It and the `glossary` workflow (`.github/workflows/glossary.yml`) run on every PR, and each bails out on the other kind: `glossary` in its first step, `gates` in the gate list it builds. On a PR from a `mintswarm-glossary/*` branch, `gates-matrix` lists one entry in place of the gates, `no gates: glossary PR`, whose job runs no step and succeeds, so no gate runs, and no `pipeline.gates.run` entry may take that name; the `glossary` workflow checks such a PR instead, with one check, `glossary`, which fails when the change touches anything but the glossary or the glossary fails `mintswarm-glossary check`. On any other PR, the `glossary` job finds nothing to check, runs no further step and succeeds. The ruleset does not require them yet, nor the branch being up to date with `master`.

## Releases

- One version for the whole workspace, SemVer; `0.y.z` until the protocol and config are stable (a minor bump may break).
- A release is an annotated tag `vX.Y.Z` on a commit of `master`. Pushing the tag runs cargo-dist (`.github/workflows/release.yml`, settings in `dist-workspace.toml`), which publishes a binary archive per released package (`mintswarm-runner`, `mintswarm-server`, `mintswarm-glossary` and `mintswarm-tenets`) for `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, each with its SHA-256 checksum (built on Ubuntu 24.04, so a host needs glibc 2.39 or newer), plus dist's source tarball (`source.tar.gz` with its checksum) and a combined `sha256.sum`, to the tag's GitHub release. Beside them, the `pack-tooling` job (`.github/workflows/pack-tooling.yml`) publishes the tooling archive `mintswarm-tooling.tar.xz` with its `mintswarm-tooling.tar.xz.sha256`, built by `cargo xtask pack tooling` from the files of the tagged commit that `packaging/release/tooling.txt` lists, and the `pack-plugin` job (`.github/workflows/pack-plugin.yml`) publishes the plugin archive `mintswarm-session-plugin.tar.xz` with its `mintswarm-session-plugin.tar.xz.sha256`, built by `cargo xtask pack plugin` from the session plugin of the tagged commit and the bundles `pnpm --dir mcp build` writes; neither is in dist's combined `sha256.sum`. Only the publishing job runs in the protected `release` environment and may write to the repository. The container image build on a tag is planned; signing happens only in the protected `release` environment.
- Patch for an older line: create `release/X.Y` from the `vX.Y.Z` tag, cherry-pick the fix from `master` (`git cherry-pick -x`), tag `vX.Y.(Z+1)` on that branch. Fixes always land on `master` first.
- Pre-releases: an ordinary PR first sets the workspace version to `X.Y.Z-rc.N`, then the merged commit is tagged `vX.Y.Z-rc.N`. dist marks its GitHub release as a pre-release.
- The keeper makes the annotated tag of a release or a pre-release on a commit of `master` with `mintswarm-server tool tag-release`, on the maintainer's request recorded as a keeper Q&A record. It refuses a tag that exists, a commit that is not on `master`, and a commit whose workspace version is not the tag's ([Tagging a release as the keeper](crates/server/README.md#tagging-a-release-as-the-keeper-tool-tag-release)).

## Local checks

The gates are the `pipeline.gates.run` entries of `.mintswarm/config.yaml`; `.github/workflows/gates.yml` runs each selected one as its own check, and `mintswarm-runner tool run-gates --worktree DIR` on a job's worktree DIR runs the gates the gate selection rule picks for the job's change, in-process, and reports the others as skipped. A gate runs when a changed path matches one of its `paths`, or when a changed crate, or a crate depending on one, is in its `crates`; its units are then those crates, which replace `{packages}` and `{lib_packages}` in its command. A crate is changed when a path under its directory or in its `pipeline.gates.crate_inputs` changes. A gate's `paths` cover what its command reads that Cargo cannot see: a live check takes each file and directory it reads as an argument, which its `paths` declare, and a crate's tests read only inside their own crate; the `gate-paths` gate enforces both. Four tests read outside their crate. The runner's model test reads the model files under `build/models` through `MINTSWARM_EMBED_DIR`, whose content the pins file in the runner's `tests/fixtures/` fixes. The session listener's interop test in `mintswarm-server` reads `build/mcp/session-plugin/listener.mjs`, which its gate `rust-test-listener-interop` builds from `mcp/**` and `api/proto/**` first; the gate's `paths` cover those inputs. The web client's subscribe test in `mintswarm-server` reads `build/web/api/subscribe-probe.mjs`, which its gate `rust-test-web-api-interop` builds from `web/packages/api/**`, `web/scripts/**`, `mcp/scripts/**` and `api/**` first, and its gate's `paths` cover them the same way. The memory store's end-to-end test in `mintswarm-server` reads the runner binary and `build/mcp/{session-mcp,job-mcp}/index.mjs`, which its gate `rust-test-memory-e2e` builds from `mcp/**` and `api/proto/**` first, and its gate's `paths` cover them the same way. `pipeline.gates.run_all` lists the inputs whose change runs every gate: `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/config.toml`, `.github/workflows/gates.yml` and `Makefile`; a change to `.mintswarm/config.yaml` runs every gate too, without being listed. Locally, `mintswarm-runner tool gate-select --worktree . --cache DIR` keys each selected unit by its gate's command, its inputs and the output of the `pipeline.gates.toolchain` probes, and skips the units whose key has a recorded pass under `DIR`; gates with `cache: false` are never skipped, and `--no-cache` turns the lookup off. `.mintswarm/dogfood/gate-select.sh` passes both options through to the tool; `tool run-gates --worktree . --cache DIR` looks passes up the same way, reports a gate whose every unit is cached as a cached pass, records new passes and evicts; CI never reads the cache. Before pushing, run the same commands: each entry's `command`, on its own from the repository root, for example in a subshell `( … )`, since some of them `cd` into `web/` and the next one expects the root again. By hand, replace `{packages}` and `{lib_packages}` in a command with `--workspace`.

The Rust gates run cargo through the `Makefile`'s `cargo-*` targets, as `make -f Makefile cargo-SUB -- ARGS` (`cargo-build`, `cargo-clippy`, `cargo-nextest`, `cargo-test` and `cargo-xtask`): each runs its one cargo command with the words after the `--`, so by hand `{packages}` becomes `--workspace` after the `--`, and no word there may contain `=`, which make would read as a variable. These targets run no cargo-sweep: a gate round sweeps once, after its last gate. `make build` and `make test` build the whole workspace with `--all-targets` (`make test` then runs every test), and run cargo-sweep around the command, so `build/target` keeps only what that command used.

`whitespace` needs the work branch fetched (`origin/master` here). Some gates need tools beyond the Rust and Python toolchains: `black` for `python-format`, `cargo-nextest` for `rust-test`, `cargo-sweep` for `make build`, `make test`, a gate round's sweep and the runner's tests, a local PostgreSQL built with ICU, the default from 16 on (`initdb` and `postgres` on `PATH`, through `pg_config`, or in `MINTSWARM_PG_BIN`) or `docker` or `podman` with the `postgres:17` image already pulled for `rust-test-postgres` and `rust-test-memory-e2e`, `openssl` for `rust-test-memory-e2e`, `yq` for the dogfood selftests, and Node and `pnpm` for `proto-lint`, the `typescript-*` gates, `rust-test-listener-interop`, `rust-test-web-api-interop` and `rust-test-memory-e2e`, which install buf and the TypeScript tools from `web/pnpm-lock.yaml` and `mcp/pnpm-lock.yaml` through `web-install.sh`. Use the versions CI uses: `make required-versions`, which itself needs `yq`, lists each tool's version with the file that pins it.

Building `mintswarm-runner` links onnxruntime statically from `build/ort`, and its tests read the bge-small model files in `build/models`; neither is fetched by a build or a test. Fetch both once per checkout, each pinned and checked against the SHA-256 the repository records: `cargo xtask ort-fetch --cargo-config .cargo/config.toml` and `cargo xtask model-fetch --pins crates/runner/tests/fixtures/bge-small-en-v1.5.tsv --dir build`. Each does nothing when its files are already in place. A pinned onnxruntime archive exists only for x86_64 and aarch64 Linux and aarch64 macOS; the runner cannot be built on any other host until `xtask/src/ort.tsv` gains a row for it. New job worktrees copy both from the main checkout, `runner-at-base.sh` copies `build/ort` into the merge-base worktrees it builds in, and CI restores both from its Actions cache, fetching only on a miss.

The gate commands write their build output only under the git-ignored `build/` at the repository root, never next to sources. The dependency install (`web-install.sh`) writes `node_modules/` under `web/` and `mcp/`, which is a dependency install, not build output.
