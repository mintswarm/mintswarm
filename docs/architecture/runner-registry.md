# Runner registry

The runner registry is the control plane's record of the runners registered to its projects: the registration tokens that let a new runner register, one `runners` row per registered runner, the rule that ties a runner's repository remotes to its project, each runner's capability history, runner revocation, and the daily cleanup of runners gone offline. Serving `Register` and `Authenticate`, token verification and access tokens are in [authentication.md](authentication.md) and the [runner protocol](runner-protocol.md); this document describes the store under them. The design is §7.1 and §8 of [#892](https://github.com/mintswarm/mintswarm/issues/892).

## Where it lives

- [`crates/core/src/registry.rs`](../../crates/core/src/registry.rs): `PgRegistry`, the store in Postgres, with every SQL text it sends, `Registration`, `Registered`, `RunnerRegistration`, `TokenGrant`, `TokenId` and `RegistryError`.
- [`crates/domain/src/hosting.rs`](../../crates/domain/src/hosting.rs): `RemoteRepository`, which reads a git remote URL as a host and an `owner/name`.
- [`crates/core/src/runner_link.rs`](../../crates/core/src/runner_link.rs): `RunnerLink::hello`, which checks revocation and remotes and records capabilities at every `Hello`, and the revocation checks of claims, heartbeats, ingest, blob puts, permission requests, blob gets, directive feeds, directive receipts and directive delivery reads ([job-queue.md](job-queue.md#assignment), [runner-protocol.md](runner-protocol.md#session)).
- [`crates/core/src/executor/prune.rs`](../../crates/core/src/executor/prune.rs): the `prune_runners` handler and `RUNNER_OFFLINE_RETENTION`.
- [`crates/core/src/testing/registry.rs`](../../crates/core/src/testing/registry.rs): `register_runner`, which registers a runner for test fixtures.
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261203221632_runner_registry.up.sql`; `runners.revoked_at` from `20261204014144_runner_service.up.sql`, and `runners.account_nickname` from `20261216115108_runner_account_nickname.up.sql`.
- [`crates/core/tests/registry_pg.rs`](../../crates/core/tests/registry_pg.rs): the Postgres tests, and [`crates/core/src/registry/unanswered_test.rs`](../../crates/core/src/registry/unanswered_test.rs) those of the [limits](#limits).

## The tables

- **`runners`**, one row per registered runner: besides the presence columns ([job-queue.md](job-queue.md#assignment)), among them `account_nickname`, the account nickname its latest `Hello` named, NULL for none, its `project_id`, its Ed25519 `public_key` (the raw 32 bytes), `registered_at`, `host`, `protocol_minor`, `tags` and `revoked_at`, set when it is [revoked](#revocation). The CHECK `runners_registered` requires a 32-byte key and a project, so every row is a registered runner.
- **`registration_tokens`**, one row per token: `token_id`, `project_id` (deleted with the project), `token_sha256` (unique, lowercase hex), the `tags` it gives a runner, `created_at`, `expires_at`, `max_uses` (at least 1), `uses` (from 0 up to `max_uses`) and `revoked_at`.
- **`runner_capabilities`**, a runner's capability history, deleted with the runner: `id`, `runner_id`, `observed_at`, `hello_sha256` (lowercase hex) and `capabilities`. The index `runner_capabilities_latest` on `(runner_id, id DESC)` reads a runner's latest row.

A runner serves one project, its `project_id`: runners for several projects are separate runner directories, each with its own `join` and its own [tracker corpus](tracker-corpus.md#one-project-per-runner-directory).

Every time the registry stores or compares is the plane's clock, `statement_timestamp()`.

## Tokens

A registration token is a high-entropy secret the operator hands a new runner. The plane stores only the sha256 hex of its plaintext, computed in Rust, never the plaintext: a lookup by hash finds it, and a random token needs no salted or slow hash.

- `PgRegistry::create_token(project, plaintext, ttl, max_uses, tags)` stores a token expiring `ttl` after the plane's clock. A use limit of 0 is refused.
- `PgRegistry::revoke_token(token)` sets `revoked_at`, true when the token was not revoked before.
- `PgRegistry::use_token_in(tx, plaintext)`, crate-internal, uses the token once in the caller's transaction, a [`LimitedTx`](job-queue.md#the-postgres-store), with one conditional `UPDATE`: it raises `uses` only while the token is not revoked, not expired and below `max_uses`, and gives its id, project and tags. Two uses racing for a token's last use never both succeed. A missing, expired, revoked or used-up token is one error class, `RegistryError::InvalidToken`. A rollback gives the use back.

## Registration

`PgRegistry::register(Registration { runner, token, public_key, host, protocol_minor, remotes })` runs in one READ COMMITTED transaction:

1. It refuses a runner id that would read back as a plane instance's or a console session's holder (`plane:…` or `session:…`), an id already stored, and a key that is not 32 bytes. The caller, the `Register` service, chooses the id.
2. It uses the token.
3. It checks every remote against the token's project, as [the remote rule](#the-remote-rule) says. A mismatch is `RegistryError::RepositoryMismatch` with the remote.
4. It inserts the runner's row: `online`, with no workers and no instance holding its stream, the token's project and tags, and `last_seen` and `registered_at` at the plane's clock.
5. It appends a `runner_registered` event about the runner to the [job log](job-log.md#subjects), the last lock it takes.

Any refusal rolls the transaction back, so a refused registration uses up no token and stores no runner. A registered runner is not live until its first `Hello`.

A commit that got no answer may have registered the runner. The same registration tried again blindly is then refused with `RegistryError::RunnerExists`: the first try registered it.

## The remote rule

A runner lists the remotes of the stores it holds, possibly none, at registration and at every `Hello`. Every listed remote must name one of its project's repositories (`project_repositories`), or the registration fails and the `Hello` is rejected with nothing written. The registry reads remotes on the plane's configured git host, `github.git` in `mintswarm.yaml` and `github.com` by default ([GitHub host settings](runner-protocol.md#github-host-settings)): `PgRegistry::with_git_host` and `RunnerLink::with_git_host` set it. `RemoteRepository::parse` reads three forms on that host `<git>`, each optionally ending in `.git` and a `/`:

- `https://<git>/owner/name`, whose whole authority, port included, is compared with the host in canonical form: ASCII lower case, with a `:443` port dropped;
- `ssh://git@<hostname>[:port]/owner/name`, whose hostname alone is compared with the host's, in ASCII lower case;
- `git@<hostname>:owner/name`, whose hostname alone is compared the same way.

It requires exactly two non-empty path segments and refuses any other scheme, host or shape. A remote matches a repository when the host is the same and the `owner/name` is equal in ASCII lower case, so a remote on any other host is refused. `PgRegistry::check_remotes(runner, remotes)` applies the rule for a `Hello` and gives the runner's project, or `RegistryError::UnknownRunner` for a runner that is not registered.

## Capability history

`PgRegistry::record_capabilities(runner, capabilities)`, which `RunnerLink::hello` calls before the presence write, so a failure leaves the runner not live, runs in one transaction. It locks the runner's row, refuses a revoked runner with `RegistryError::Revoked`, computes the sha256 hex of the capabilities' JSON text in SQL, and, only when that differs from the latest `runner_capabilities` row's `hello_sha256`, adds a row and appends a `capabilities_changed` event about the runner to the job log, whose body holds the hash and the capabilities. An identical `Hello` adds neither. Runner selection reads the current capabilities from the presence row and the recent ones from `runner_capabilities`, never from the log.

## Revocation

A runner is revoked for good: its row stays, and its id is never registered again.

- `PgRegistry::revoke_runner(runner)` runs in one READ COMMITTED transaction. It locks the runner's row, sets `revoked_at` to the plane's clock and clears `connected_instance` where `revoked_at` is null, then appends a `runner_revoked` event about the runner to the [job log](job-log.md#subjects), the last lock it takes. It gives true when it revoked the runner, false having written nothing when it was revoked already, and `RegistryError::UnknownRunner` for a runner that is not registered.
- `PgRegistry::runner_registration(runner)` gives the runner's project and whether it is revoked, or `None` for a runner that is not registered.
- `RunnerLink` checks it at every call. A `Hello` from a revoked runner is answered `HelloOutcome::Revoked` with nothing written; a claim, heartbeat, ingest, blob put, permission request or blob get fails with `RunnerLinkError::Revoked` before it reads or writes anything.
- A revocation that commits during a call stops it at the next write that locks the runner's row. Six writes do: the capability write, each take, each permission request, each question-set request, each renewal and each stored event. `record_capabilities` locks the row `FOR UPDATE` and refuses a revoked runner with `RegistryError::Revoked`, which `hello` answers as `Revoked`. Each take of a claim (`PgJobQueue::take_unless_revoked`) locks it `FOR SHARE` after the queue's lock, and so do a permission request's transaction (`RunnerLink::permission_request`) and a question-set request's (`RunnerLink::question_set_request`), before their fence read; the renewal of a heartbeat (`PgJobQueue::renew_unless_revoked`) and each event ingest stores lock it `FOR SHARE` first. Each does nothing for a revoked runner. `revoke_runner`'s `FOR UPDATE` therefore commits either before such a write reads the row or after it commits. Ingest then reports the event it stopped at as failed with `EventError::Revoked`, beside the committed watermark. A blob put checks revocation only at the start of the call and locks no row; that is harmless, since a blob is content-addressed and a stored blob is never acknowledged on its own. A blob get writes nothing; it checks revocation at the start and also locks the row `FOR SHARE` before its fence read, so a revocation committed during it stops it too.
- The presence writes skip a revoked runner, so it never becomes live again: a `Hello` that races the revocation finds its capability write refused or its presence write skipped, and is answered `Revoked` too, with nothing written. Clearing the instance makes it not live at once, so the assigner moves its assignments; leases it holds lapse at their expiry, since its heartbeats are refused.

## Cleanup

The plane-wide `prune_runners` job runs every `PRUNE_INTERVAL` (one day), as a repeating job of the [plane executor](job-queue.md#the-plane-executor). Its handler calls `PgRegistry::prune_offline(RUNNER_OFFLINE_RETENTION)`, 14 days, and completes with a usage of `{"deleted": …}`.

`prune_offline` runs in one transaction. One `DELETE` removes every runner whose `last_seen` is older than the plane's clock less the retention, that is not revoked and that no job's `assigned_runner` names; the delete takes the capability history with it, and the runner's [directives](runner-protocol.md#work), settled or not. Then it appends one `runner_removed` event per removed runner, so the job log's head lock comes after every row lock. The job log's acknowledgement watermarks are left as they are. A runner a job is still assigned to is kept; the assigner moves the assignment once the runner is unseen, and a later run removes it. A revoked runner is always kept, so the cleanup never undoes a revocation: its `Hello` keeps answering `Revoked`, and `register` keeps refusing its id as taken.

## Limits

Every transaction of the registry is a [`LimitedTx`](job-queue.md#the-postgres-store) with the job queue's lock wait, 10 s, and an answer limit of that lock wait and the answer margin, 30 s, for each statement and the commit: `register`, `revoke_runner` and `record_capabilities`. `prune_offline` waits the [longer limit](job-queue.md#the-postgres-store) for each answer instead. `PgRegistry::new` takes the queue's default bounds, which are those of the queue `serve` builds, and the runner link gives its registry its queue's bounds.

- **Row locks.** A transaction that waits longer than the lock wait for a runner's row fails with the server's lock error, `RegistryError::Query` with SQLSTATE `55P03`, not with a missing answer.
- **Missing answers.** A missing answer is `RegistryError::Unanswered`, and the connection is closed, never returned to the pool. A commit that got none may have happened: `RegistryError::may_have_committed()` is true, and so is that of a `RunnerLinkError::Registry` wrapping it.
- **Single calls.** `create_token`, `revoke_token`, `check_remotes` and `runner_registration` are single statements under the same answer limit, with no lock wait of their own. A write among them, `create_token` or `revoke_token`, commits by itself, so its missing answer may have committed, and its long wait for a row reads as a missing answer.
- **Refusals.** A refusal, an unknown or revoked runner, unchanged capabilities and a runner revoked already roll the transaction back and return the connection to the pool, having written nothing.

## Decisions

- The registry is #892's `registry` package, with the `projects` table in #909; every listed remote is checked at registration and at every `Hello`: [#892's approved decomposition](https://github.com/mintswarm/mintswarm/issues/892#issuecomment-7283407095).
- A revoked runner keeps its row with `revoked_at` set, is refused at every call, is skipped by the presence writes and is kept by the cleanup: [#235](https://github.com/mintswarm/mintswarm/issues/235).
- A capability change adds a `runner_capabilities` row and a runner event in the job log, the plane's single history log; the table is kept so runner selection never searches the log: [#234, maintainer decision on the AC3 event](https://github.com/mintswarm/mintswarm/issues/234).
