# Runner registry

The runner registry is the control plane's record of the runners registered to its projects: the registration tokens that let a new runner register, one `runners` row per registered runner, the rule that ties a runner's repository remotes to its project, each runner's capability history, and the daily cleanup of runners gone offline. Serving `Register` and `Authenticate`, token verification and access tokens are in [authentication.md](authentication.md) and the [runner protocol](runner-protocol.md); this document describes the store under them. The design is §7.1 and §8 of [#892](https://github.com/mintswarm/mintswarm/issues/892).

## Where it lives

- [`crates/core/src/registry.rs`](../../crates/core/src/registry.rs): `PgRegistry`, the store in Postgres, with every SQL text it sends, `Registration`, `Registered`, `TokenGrant`, `TokenId` and `RegistryError`.
- [`crates/domain/src/hosting.rs`](../../crates/domain/src/hosting.rs): `RemoteRepository`, which reads a git remote URL as a host and an `owner/name`.
- [`crates/core/src/runner_link.rs`](../../crates/core/src/runner_link.rs): `RunnerLink::hello`, which checks remotes and records capabilities at every `Hello` ([job-queue.md](job-queue.md#assignment)).
- [`crates/core/src/executor/prune.rs`](../../crates/core/src/executor/prune.rs): the `prune_runners` handler and `RUNNER_OFFLINE_RETENTION`.
- [`crates/core/src/testing/registry.rs`](../../crates/core/src/testing/registry.rs): `register_runner`, which registers a runner for test fixtures.
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261203221632_runner_registry.up.sql`.
- [`crates/core/tests/registry_pg.rs`](../../crates/core/tests/registry_pg.rs): the Postgres tests.

## The tables

- **`runners`**, one row per registered runner: besides the presence columns ([job-queue.md](job-queue.md#assignment)), its `project_id`, its Ed25519 `public_key` (the raw 32 bytes), `registered_at`, `host`, `protocol_minor` and `tags`. The CHECK `runners_registered` requires a 32-byte key and a project, so every row is a registered runner.
- **`registration_tokens`**, one row per token: `token_id`, `project_id` (deleted with the project), `token_sha256` (unique, lowercase hex), the `tags` it gives a runner, `created_at`, `expires_at`, `max_uses` (at least 1), `uses` (from 0 up to `max_uses`) and `revoked_at`.
- **`runner_capabilities`**, a runner's capability history, deleted with the runner: `id`, `runner_id`, `observed_at`, `hello_sha256` (lowercase hex) and `capabilities`. The index `runner_capabilities_latest` on `(runner_id, id DESC)` reads a runner's latest row.

Every time the registry stores or compares is the plane's clock, `statement_timestamp()`.

## Tokens

A registration token is a high-entropy secret the operator hands a new runner. The plane stores only the sha256 hex of its plaintext, computed in Rust, never the plaintext: a lookup by hash finds it, and a random token needs no salted or slow hash.

- `PgRegistry::create_token(project, plaintext, ttl, max_uses, tags)` stores a token expiring `ttl` after the plane's clock. A use limit of 0 is refused.
- `PgRegistry::revoke_token(token)` sets `revoked_at`, true when the token was not revoked before.
- `PgRegistry::use_token_in(tx, plaintext)` uses the token once in the caller's transaction with one conditional `UPDATE`: it raises `uses` only while the token is not revoked, not expired and below `max_uses`, and gives its id, project and tags. Two uses racing for a token's last use never both succeed. A missing, expired, revoked or used-up token is one error class, `RegistryError::InvalidToken`. A rollback gives the use back.

## Registration

`PgRegistry::register(Registration { runner, token, public_key, host, protocol_minor, remotes })` runs in one READ COMMITTED transaction:

1. It refuses a runner id that would read back as a plane instance's holder (`plane:…`), an id already stored, and a key that is not 32 bytes. The caller, the `Register` service, chooses the id.
2. It uses the token.
3. It checks every remote against the token's project, as [the remote rule](#the-remote-rule) says. A mismatch is `RegistryError::RepositoryMismatch` with the remote.
4. It inserts the runner's row: `online`, with no workers and no instance holding its stream, the token's project and tags, and `last_seen` and `registered_at` at the plane's clock.
5. It appends a `runner_registered` event about the runner to the [job log](job-log.md#subjects), the last lock it takes.

Any refusal rolls the transaction back, so a refused registration uses up no token and stores no runner. A registered runner is not live until its first `Hello`.

## The remote rule

A runner lists the remotes of the stores it holds, possibly none, at registration and at every `Hello`. Every listed remote must name one of its project's repositories (`project_repositories`), or the registration fails and the `Hello` is rejected with nothing written. `RemoteRepository::parse` reads three forms, each optionally ending in `.git` and a `/`:

- `https://github.com/owner/name`
- `ssh://git@github.com[:port]/owner/name`
- `git@github.com:owner/name`

It requires exactly two non-empty path segments and refuses any other scheme, host or shape; the hostname is matched in any case. A remote matches a repository when the host is the same and the `owner/name` is equal in ASCII lower case. Only `github.com` maps to a host, so a remote on any other host is refused. `PgRegistry::check_remotes(runner, remotes)` applies the rule for a `Hello` and gives the runner's project, or `RegistryError::UnknownRunner` for a runner that is not registered.

## Capability history

`PgRegistry::record_capabilities(runner, capabilities)`, which `RunnerLink::hello` calls before the presence write, so a failure leaves the runner not live, runs in one transaction. It locks the runner's row, computes the sha256 hex of the capabilities' JSON text in SQL, and, only when that differs from the latest `runner_capabilities` row's `hello_sha256`, adds a row and appends a `capabilities_changed` event about the runner to the job log, whose body holds the hash and the capabilities. An identical `Hello` adds neither. Runner selection reads the current capabilities from the presence row and the recent ones from `runner_capabilities`, never from the log.

## Cleanup

The plane-wide `prune_runners` job runs every `PRUNE_INTERVAL` (one day), as a repeating job of the [plane executor](job-queue.md#the-plane-executor). Its handler calls `PgRegistry::prune_offline(RUNNER_OFFLINE_RETENTION)`, 14 days, and completes with a usage of `{"deleted": …}`.

`prune_offline` runs in one transaction. One `DELETE` removes every runner whose `last_seen` is older than the plane's clock less the retention and that no job's `assigned_runner` names; the delete takes the capability history with it. Then it appends one `runner_removed` event per removed runner, so the job log's head lock comes after every row lock. The job log's acknowledgement watermarks are left as they are. A runner a job is still assigned to is kept; the assigner moves the assignment once the runner is unseen, and a later run removes it.

## Decisions

- The registry is #892's `registry` package, with the `projects` table in #909; every listed remote is checked at registration and at every `Hello`: [#892's approved decomposition](https://github.com/mintswarm/mintswarm/issues/892#issuecomment-7283407095).
- A capability change adds a `runner_capabilities` row and a runner event in the job log, the plane's single history log; the table is kept so runner selection never searches the log: [#234, maintainer decision on the AC3 event](https://github.com/mintswarm/mintswarm/issues/234).
